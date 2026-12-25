//! Rust-only, no C# counterpart: a collection shown across folders ("Open all (every folder)"). The window has no
//! folder then, so no session, sibling folder, Explorer order or file action; what reads, rates and edits photos works
//! as in a folder.
//!
//! Every file action is refused, from the moment a list is asked for, at the place all of its kind pass
//! (`submit_queued`, `begin_file_batch`, the file Undo, the duplicate cleanup), and [`list_view_allows`] refuses a
//! command that nothing has decided about.

use std::collections::HashSet;
use std::sync::Arc;

use pr_core::catalog::types::CatalogEntry;
use pr_core::text::dotnet_path::get_directory_name;
use pr_core::text::{eq_ignore_case, ignore_case_key};

use super::batch::image_paths;
use super::collections::{entry_keys, is_quick_name};
use super::navigation::OpenPurpose;
use super::state::{ChangeSet, EventStatus, MainViewModel};
use crate::coordinators::folder_load::state::{CatalogSource, ListReport};
use crate::input::review_command::ReviewCommandType;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::menus::collections::display_name;

/// A longer collection is not opened.
pub const MAX_LIST_PHOTOS: usize = 20_000;

/// Whether the dispatcher runs `kind` while a list is shown. An allow-list: a new command is refused until it is named
/// here. Undo is let through, and the view model refuses one that would act on files.
pub fn list_view_allows(kind: ReviewCommandType) -> bool {
    use ReviewCommandType as C;
    matches!(
        kind,
        C::Fullscreen
            | C::ExitFullscreen
            | C::Close
            | C::FirstImage
            | C::LastImage
            | C::Undo
            | C::ToggleCompare
            | C::Skip
            | C::ToggleFit
            | C::ZoomIn
            | C::ZoomOut
            | C::ZoomActualSize
            | C::ToggleInfoOverlay
            | C::Next
            | C::Previous
            | C::ClickZoom
            | C::FitWidth
            | C::FitHeight
            | C::ToggleKeepZoom
            | C::OpenFolder
            | C::CustomZoom
            | C::ToggleCaptureMember
            | C::FitWidth2
            | C::Refresh
            | C::OpenInDefaultEditor
            | C::SetRating
            | C::SetFlag
            | C::SetLabel
            | C::ToggleQuickCollection
            | C::MarkForSurvey
            | C::ToggleSurvey
            | C::SurveyPrevious
            | C::SurveyNext
            | C::SurveyDrop
            | C::ExportJpeg
            | C::ToggleEdit
            | C::EditSelect
            | C::EditAdjust
            | C::EditReset
            | C::ShowGrid
            | C::ShowLoupe
            | C::ShowDevelop
            | C::TwoPhotoView
            | C::TogglePanels
            | C::GridMove
            | C::CellSize
            | C::WorkspaceEscape
            | C::ZoomToggleActual
            | C::ToggleFilterBar
            | C::ToggleBeforeAfter
            | C::ToggleCrop
            | C::CopyEdits
            | C::PasteEdits
            | C::EditUndo
            | C::SelectAll
            | C::EditRedo
            | C::EditTurn
            | C::AddKeywords
    )
}

/// A collection and the photos it held when it was asked for.
#[derive(Debug, Clone)]
pub(super) struct PhotoList {
    pub name: String,
    pub paths: Arc<[String]>,
}

#[derive(Debug, Default)]
pub(super) struct ListState {
    /// The list on screen; `None` while a folder is.
    pub shown: Option<PhotoList>,
    /// The list whose scan runs.
    pub loading: Option<PhotoList>,
    /// What the load has to say; the first present would else clear it.
    notice: Option<String>,
    /// Classic asked for the folder of the current photo and the list is still there.
    classic_exit: bool,
    /// Why that folder was not opened, when the list still being read will write its own text over it.
    classic_reason: Option<EventStatus>,
}

impl ListState {
    pub(super) fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }
}

impl MainViewModel {
    /// A list of photos from several folders is on screen.
    pub fn is_list_view(&self) -> bool {
        self.list.shown.is_some()
    }

    /// The name of the collection shown across folders, as the header has it.
    pub fn list_title(&self) -> Option<String> {
        self.list.shown.as_ref().map(|list| self.collection_title(&list.name))
    }

    fn collection_title(&self, name: &str) -> String {
        self.with_ctx(|ctx| display_name(name, ctx.texts.code()))
    }

    fn language(&self) -> String {
        self.with_ctx(|ctx| ctx.texts.code().to_owned())
    }

    /// No file action runs while a list is shown, or while its scan runs: the photos of the folder left behind are
    /// still on screen then, and the list replaces them before the action ends.
    pub(super) fn files_are_refused(&self) -> bool {
        self.list.shown.is_some() || self.list.loading.is_some()
    }

    /// The refusal of what would act on files, or on the folder a list does not have.
    pub fn show_not_in_list(&mut self) -> ChangeSet {
        let text = workspace_texts::text_for(&self.language(), WorkspaceText::NotInList);
        self.set_failure_status(&text)
    }

    /// "Open all (every folder)": shows the photos of the collection `name` from all their folders. Workspace layout
    /// only. What is on screen stays when the collection is empty, too long, or none of it can be shown.
    pub fn open_collection_everywhere(&mut self, name: &str) -> ChangeSet {
        if self.is_closed || !self.workspace_layout_on() {
            return ChangeSet::default();
        }
        let paths = match self.collections.paths_of(name) {
            Some(paths) => paths,
            // Not stored until something is put into it.
            None if is_quick_name(name) => Arc::from(Vec::new()),
            None => return ChangeSet::default(),
        };
        let list = PhotoList {
            name: name.to_owned(),
            paths,
        };
        self.load_photo_list(list, None)
    }

    /// Reads the shown list again, with the members the collection has now.
    pub fn run_list_again(&mut self) -> ChangeSet {
        if self.is_closed {
            return ChangeSet::default();
        }
        let Some(mut list) = self.list.shown.clone() else {
            return ChangeSet::default();
        };
        if let Some(paths) = self.collections.paths_of(&list.name) {
            list.paths = paths;
        }
        let current = self.catalog.current().map(|entry| entry.path().to_owned());
        self.load_photo_list(list, current.as_deref())
    }

    /// Opens `list`, or says why not.
    pub(super) fn load_photo_list(&mut self, list: PhotoList, initial_path: Option<&str>) -> ChangeSet {
        let count = list.paths.len();
        if count == 0 || count > MAX_LIST_PHOTOS {
            let title = self.collection_title(&list.name);
            let code = self.language();
            let text = if count == 0 {
                workspace_texts::list_empty(&code, &title, &ListReport::default())
            } else {
                workspace_texts::list_too_long(&code, &title, count, MAX_LIST_PHOTOS)
            };
            return self.set_failure_status(&text);
        }
        let source = CatalogSource::List {
            title: self.collection_title(&list.name),
            paths: Arc::clone(&list.paths),
        };
        self.open_requests += 1;
        let result = self.start_source_load(&source, initial_path, OpenPurpose::List, self.open_requests);
        // After the load started: a load forgets the list that was on its way.
        self.list.loading = Some(list);
        result
    }

    /// Back to the folder shown before the list.
    pub fn leave_list_view(&mut self) -> ChangeSet {
        if self.list.shown.is_none() && self.list.loading.is_none() {
            return ChangeSet::default();
        }
        let Some(folder) = self.shown_folder.clone() else {
            return ChangeSet::default();
        };
        self.open_folder_of_list(&folder, None)
    }

    /// Classic has no list: the folder of the photo on screen is opened on it.
    pub(super) fn leave_list_for_classic(&mut self) -> ChangeSet {
        let current = self
            .list
            .shown
            .as_ref()
            .and_then(|_| self.catalog.current())
            .map(|entry| entry.path().to_owned());
        match current.as_deref().and_then(get_directory_name) {
            Some(folder) => {
                self.list.classic_exit = true;
                self.list.classic_reason = None;
                self.open_folder_of_list(&folder, current.as_deref())
            }
            None => self.leave_list_view(),
        }
    }

    /// An open ended and Classic still shows the list: the one for the current photo's folder was refused or failed.
    /// Classic has no way out of a list, so the previous folder is opened, once.
    pub(super) fn fall_back_from_classic_list(&mut self) -> ChangeSet {
        if !self.list.classic_exit || self.is_closed || self.workspace_layout_on() || !self.is_list_view() {
            return ChangeSet::default();
        }
        if self.pending_open.is_some() || self.pending_ownerships > 0 {
            if !self.event_status.text.is_empty() {
                self.list.classic_reason = Some(self.event_status.clone());
            }
            return ChangeSet::default();
        }
        self.list.classic_exit = false;
        let reason = self.list.classic_reason.take();
        let notice = if self.folder_open_error.is_empty() {
            reason.unwrap_or_else(|| self.event_status.clone())
        } else {
            EventStatus::failure(self.folder_open_error.clone())
        };
        let result = self.leave_list_view();
        if !notice.text.is_empty() {
            // Numbered after the open just asked for, so that its end says why the folder is another one.
            self.open_notice = Some((self.open_requests + 1, notice));
        }
        result
    }

    fn open_folder_of_list(&mut self, folder: &str, initial_path: Option<&str>) -> ChangeSet {
        match self.open_folder(folder, initial_path) {
            Ok(changes) => changes,
            Err(error) => {
                self.log.error("Could not leave the list", Some(&error));
                ChangeSet::default()
            }
        }
    }

    /// A folder is on screen again.
    pub(super) fn end_list_view(&mut self) {
        self.list.notice = None;
        self.list.classic_exit = false;
        self.list.classic_reason = None;
        if self.list.shown.take().is_some()
            && let Some(preload) = &self.preload_controller
        {
            preload.set_window_only(false);
        }
    }

    /// The replay of `on_list_ready`. With `count` 0 the catalog was not touched and only the status says so.
    pub(super) fn apply_list_ready(&mut self, count: i32, report: &ListReport) -> ChangeSet {
        let Some(list) = self.list.loading.take() else {
            return ChangeSet::default();
        };
        let title = self.collection_title(&list.name);
        let code = self.language();
        if count == 0 {
            return self.set_failure_status(&workspace_texts::list_empty(&code, &title, report));
        }
        self.cancel_preload();
        // Before the first present, whose preload kick must not take the whole list.
        if let Some(preload) = &self.preload_controller {
            preload.set_window_only(true);
        }
        // No folder, no session: nothing of the list is saved between runs.
        self.current_session = None;
        self.list.shown = Some(list);
        let notice = workspace_texts::list_loaded(&code, count, report);
        self.list.notice = Some(notice.clone());
        let mut result = ChangeSet::default();
        if !self.skipped_entries.is_empty() {
            result.merge(self.set_skipped_entries(Vec::new()));
        }
        result.merge(self.set_folder_text(&title, count, false));
        result.merge(self.update_folder_title(None));
        result.merge(self.set_overlay_folder(""));
        self.event_status = EventStatus::info(notice);
        result.catalog_changed = true;
        result.merge(self.notify_navigation_state_changed());
        result
    }

    /// A photo taken out of the shown collection leaves the list; the position stays.
    pub(super) fn drop_left_members(&mut self) -> ChangeSet {
        let Some(list) = &self.list.shown else {
            return ChangeSet::default();
        };
        // A collection that is gone as a whole leaves the list as it is.
        let Some(members) = self.collections.members(&list.name) else {
            return ChangeSet::default();
        };
        // Only what was asked for as a member can stop being one, whatever form its path has.
        let asked: HashSet<String> = list.paths.iter().map(|path| ignore_case_key(path)).collect();
        let left = |entry: &&CatalogEntry| {
            let keys = entry_keys(entry);
            keys.iter().any(|key| asked.contains(key)) && !keys.iter().any(|key| members.contains(key))
        };
        let shown = self.catalog.entries_snapshot();
        let gone: Vec<(String, Vec<String>)> = shown
            .iter()
            .chain(self.catalog.hidden_entries())
            .filter(left)
            .map(|entry| (entry.path().to_owned(), image_paths(entry)))
            .collect();
        if gone.is_empty() {
            return ChangeSet::default();
        }
        let mut result = self.close_survey();
        let current_removed = self
            .catalog
            .current()
            .is_some_and(|current| gone.iter().any(|(path, _)| eq_ignore_case(path, current.path())));
        let mut removed = Vec::new();
        for (path, images) in gone {
            self.catalog.remove(&path);
            removed.extend(images);
        }
        result.merge(self.apply_unreadable_removed(&removed, current_removed));
        result
    }

    /// The header follows a renamed collection.
    pub(super) fn follow_list_rename(&mut self, from: &str, to: &str) -> ChangeSet {
        if let Some(list) = self.list.loading.as_mut()
            && eq_ignore_case(&list.name, from)
        {
            to.clone_into(&mut list.name);
        }
        let Some(list) = self.list.shown.as_mut().filter(|list| eq_ignore_case(&list.name, from)) else {
            return ChangeSet::default();
        };
        to.clone_into(&mut list.name);
        let title = self.collection_title(to);
        let count = i32::try_from(self.catalog.count()).unwrap_or(i32::MAX);
        let mut result = self.set_folder_text(&title, count, false);
        result.merge(self.update_folder_title(None));
        result
    }

    /// The shown, or coming, list is the one of the collection `name`.
    pub(super) fn list_is_of(&self, name: &str) -> bool {
        self.list
            .loading
            .as_ref()
            .or(self.list.shown.as_ref())
            .is_some_and(|list| eq_ignore_case(&list.name, name))
    }
}
