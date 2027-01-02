//! Rust-only, no C# counterpart: the folders shown last. The list is read once at start and written on a worker.
//! Only real folders are kept, never the title of a list or a search. Off in Basic mode.

use std::path::Path;
use std::sync::Arc;

use pr_core::library::json_store::StoreError;
use pr_core::library::recent_folders::{RecentFoldersStore, push_recent, remove_recent};

use super::state::{ChangeSet, MainViewModel};
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::recent_texts;
use crate::menus::recent::{RecentAction, RecentMenuState, path_label};

#[derive(Debug, Default)]
pub(super) struct RecentState {
    store: Option<Arc<RecentFoldersStore>>,
    folders: Vec<String>,
    /// The folder on screen has no photo of its own but subfolders.
    pub(super) empty_with_subfolders: bool,
}

impl MainViewModel {
    /// Connects the list and reads it. Once, before the first key.
    pub fn set_recent_store(&mut self, store: Arc<RecentFoldersStore>) {
        match store.load() {
            Ok(folders) => self.features.recent.folders = folders,
            Err(error) => self
                .log
                .error(&format!("The recent folders could not be read: {error}"), None),
        }
        self.features.recent.store = Some(store);
    }

    /// The folders shown last, the newest first.
    pub fn recent_folders(&self) -> &[String] {
        &self.features.recent.folders
    }

    /// A folder with photos is on screen.
    pub(super) fn note_recent_folder(&mut self, folder: &str) {
        if self.basic_mode() || self.features.recent.store.is_none() {
            return;
        }
        if self
            .features
            .recent
            .folders
            .first()
            .is_some_and(|first| first == folder)
        {
            return;
        }
        push_recent(&mut self.features.recent.folders, folder);
        let folder = folder.to_owned();
        self.write_recent(move |store| store.push(&folder));
    }

    fn write_recent(&self, change: impl FnOnce(&RecentFoldersStore) -> Result<(), StoreError> + Send + 'static) {
        let Some(store) = self.features.recent.store.clone() else {
            return;
        };
        let log = Arc::clone(&self.log);
        self.runner.run(
            "recent-folders",
            Box::new(move || {
                catch_job(
                    || {
                        if let Err(error) = change(&store) {
                            log.error(&format!("The recent folders were not saved: {error}"), None);
                        }
                    },
                    |text| log.error(&format!("The recent folders were not saved: {text}"), None),
                );
            }),
        );
    }

    /// Rust-only: the line under "no photos here, but subfolders": the folder picker starts at this folder. A key of
    /// its own would open one of them blindly, and Enter would move a photo there.
    pub(super) fn subfolder_hint(&self) -> Option<String> {
        if !self.features.recent.empty_with_subfolders || self.basic_mode() || self.has_images() {
            return None;
        }
        let key = self.settings.current().shortcuts.open_folder.clone();
        (!key.trim().is_empty()).then(|| recent_texts::subfolder_hint(&self.language_code(), &key))
    }

    /// What the "Recent folders" submenu shows; `None` adds nothing. Reads no file.
    pub fn recent_menu_state(&self) -> Option<RecentMenuState> {
        if self.basic_mode() || self.features.recent.folders.is_empty() {
            return None;
        }
        Some(RecentMenuState {
            language: self.language_code(),
            folders: self.features.recent.folders.clone(),
        })
    }

    /// An entry of that submenu was chosen.
    pub fn apply_recent_action(&mut self, action: &RecentAction) -> ChangeSet {
        if self.is_closed || self.basic_mode() {
            return ChangeSet::default();
        }
        match action {
            RecentAction::Clear => {
                self.features.recent.folders.clear();
                self.write_recent(RecentFoldersStore::clear);
                self.refresh_overlay()
            }
            RecentAction::Open(folder) => {
                if !self.file_system.directory_exists(Path::new(folder)) {
                    remove_recent(&mut self.features.recent.folders, folder);
                    let gone = folder.clone();
                    self.write_recent(move |store| store.remove(&gone));
                    let text = recent_texts::missing(&self.language_code(), folder);
                    let mut result = self.set_failure_status(&text);
                    result.merge(self.refresh_overlay());
                    return result;
                }
                match self.open_folder(folder, None) {
                    Ok(changes) => changes,
                    Err(error) => {
                        self.log.error("Could not open a recent folder", Some(&error));
                        ChangeSet::default()
                    }
                }
            }
        }
    }

    /// Where the folder picker starts while nothing is open.
    pub(super) fn recent_start_folder(&self) -> Option<String> {
        if self.basic_mode() {
            return None;
        }
        let first = self.features.recent.folders.first()?;
        self.file_system
            .directory_exists(Path::new(first))
            .then(|| first.clone())
    }

    /// The line of the empty screen; `None` without a recent folder.
    pub(super) fn recent_hint(&self) -> Option<String> {
        if self.basic_mode() {
            return None;
        }
        let first = self.features.recent.folders.first()?;
        Some(recent_texts::hint(&self.language_code(), &path_label(first)))
    }
}
