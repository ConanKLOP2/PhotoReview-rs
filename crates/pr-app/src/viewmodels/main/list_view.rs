//! Rust-only, no C# counterpart: a list of photos from several folders, which is a collection ("Open all (every
//! folder)") or the result of a search over the library (`library_roots`). The window has no
//! folder then, so no session, sibling folder, Explorer order or duplicate cleanup; what reads, rates, edits, renames,
//! moves, copies, deletes and undoes photos works as in a folder, with relative destinations taken per photo folder.
//!
//! Every file action is refused while the scan of a list runs, at the place all of its kind pass (`submit_queued`,
//! `begin_file_batch`, the file Undo, the duplicate cleanup), and [`list_view_allows`] refuses a command that nothing
//! has decided about. There is no folder lock: another window may act on the same photo, which the check of the source
//! before each action has to catch.
//!
//! A moved or renamed photo stays a member of the list under its new path, so the list read again shows it. An Undo of
//! an action on a photo the list does not hold opens the folder of that photo.
//!
//! A photo taken out of a collection leaves its list. A search result is what the search found then: nothing leaves it
//! until the search is run again. The list of a person is known by the id of the person (`people`), never by a name.

use std::collections::HashSet;
use std::sync::Arc;

use pr_core::catalog::types::CatalogEntry;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::view::SortSpec;
use pr_core::text::dotnet_path::get_directory_name;
use pr_core::text::{eq_ignore_case, ignore_case_key};

use super::batch::image_paths;
use super::collections::{entry_keys, is_quick_name};
use super::library_roots::FoundView;
use super::navigation::OpenPurpose;
use super::state::{ChangeSet, EventStatus, MainViewModel};
use crate::coordinators::file_actions::undo::ViewScope;
use crate::coordinators::folder_load::state::{CatalogSource, ListReport};
use crate::coordinators::library_query::MAX_RESULTS;
use crate::input::review_command::ReviewCommandType;
use crate::localization::face_texts;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::menus::collections::display_name;

/// A longer collection is not opened. A search has the same limit.
pub const MAX_LIST_PHOTOS: usize = MAX_RESULTS;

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
            // The feature decides what it does with a list.
            | C::Feature
            // Lists the keys or opens Settings; no file is touched.
            | C::AppKey
            | C::ZoomToggleActual
            | C::ToggleFilterBar
            | C::ToggleBeforeAfter
            | C::ToggleCrop
            | C::CopyEdits
            | C::PasteEdits
            | C::AutoTone
            | C::ToggleSpot
            | C::EditUndo
            | C::SelectAll
            | C::EditRedo
            | C::EditTurn
            | C::AddKeywords
            | C::RunAction
            | C::Recycle
            | C::MoveToFolder
            | C::CopyToFolder
            | C::RenameFile
            | C::MaskKey
            | C::GuideKey
            | C::CurveDelete
            | C::ApplyMetadataTemplate
    )
}

/// What a list was made from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ListOf {
    Collection,
    Search,
    /// The photos of the person with this id.
    Person(u32),
}

/// What a search over the library adds to its list.
#[derive(Debug, Clone)]
pub(super) struct FoundList {
    pub view: FoundView,
    /// The order the saved filter keeps.
    pub sort: Option<SortSpec>,
}

#[derive(Debug, Clone)]
pub(super) enum ListKind {
    Collection,
    Search(FoundList),
    Person { id: u32 },
}

/// A collection and the photos it held when it was asked for, a saved filter and the photos its search found, or a
/// person and the photos the stored faces name.
#[derive(Debug, Clone)]
pub(super) struct PhotoList {
    /// Of a person: the name, empty without one. It is only the title.
    pub name: String,
    pub paths: Arc<[String]>,
    pub kind: ListKind,
}

impl PhotoList {
    fn of(&self) -> ListOf {
        match self.kind {
            ListKind::Collection => ListOf::Collection,
            ListKind::Search(_) => ListOf::Search,
            ListKind::Person { id } => ListOf::Person(id),
        }
    }

    /// The name is not looked at for a person.
    pub(super) fn is(&self, of: ListOf, name: &str) -> bool {
        self.of() == of && (matches!(of, ListOf::Person(_)) || eq_ignore_case(&self.name, name))
    }
}

#[derive(Debug, Default)]
pub(super) struct ListState {
    /// The list on screen; `None` while a folder is.
    pub shown: Option<PhotoList>,
    /// The list whose scan runs.
    pub loading: Option<PhotoList>,
    /// The paths listed photos had before they were moved or renamed, for an Undo of that. Forgotten with the list.
    left: HashSet<String>,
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

    /// The coming list, else the one on screen.
    fn asked(&self) -> Option<&PhotoList> {
        self.loading.as_ref().or(self.shown.as_ref())
    }
}

impl MainViewModel {
    /// A list of photos from several folders is on screen.
    pub fn is_list_view(&self) -> bool {
        self.list.shown.is_some()
    }

    /// The name of the collection or saved filter whose list is on screen, as the header has it.
    pub fn list_title(&self) -> Option<String> {
        self.list.shown.as_ref().map(|list| self.title_of(list))
    }

    fn title_of(&self, list: &PhotoList) -> String {
        match list.of() {
            ListOf::Collection => self.with_ctx(|ctx| display_name(&list.name, ctx.texts.code())),
            ListOf::Search => list.name.clone(),
            ListOf::Person(_) if list.name.is_empty() => face_texts::unnamed(&self.language()),
            ListOf::Person(_) => list.name.clone(),
        }
    }

    /// The person whose list is on screen.
    pub(super) fn shown_person(&self) -> Option<u32> {
        match self.list.shown.as_ref()?.kind {
            ListKind::Person { id } => Some(id),
            _ => None,
        }
    }

    /// The person whose list is shown, or coming.
    pub(super) fn asked_person(&self) -> Option<u32> {
        match self.list.asked()?.kind {
            ListKind::Person { id } => Some(id),
            _ => None,
        }
    }

    /// The person of the list was merged into another: the list is that one's now.
    pub(super) fn merge_person_list(&mut self, from: u32, into: u32, name: &str) -> ChangeSet {
        for list in [self.list.shown.as_mut(), self.list.loading.as_mut()]
            .into_iter()
            .flatten()
        {
            if list.of() == ListOf::Person(from) {
                list.kind = ListKind::Person { id: into };
            }
        }
        self.follow_list_rename(ListOf::Person(into), "", name)
    }

    /// The name of the saved filter whose result is on screen.
    pub fn found_search_name(&self) -> Option<&str> {
        self.list
            .shown
            .as_ref()
            .filter(|list| list.of() == ListOf::Search)
            .map(|list| list.name.as_str())
    }

    /// What is known about the search result on screen.
    pub(super) fn found_view(&self) -> Option<&FoundView> {
        match &self.list.shown.as_ref()?.kind {
            ListKind::Search(found) => Some(&found.view),
            _ => None,
        }
    }

    /// The shown, or coming, list is a search result.
    pub(super) fn search_list_asked(&self) -> bool {
        self.list.asked().is_some_and(|list| list.of() == ListOf::Search)
    }

    pub(super) fn language(&self) -> String {
        self.with_ctx(|ctx| ctx.texts.code().to_owned())
    }

    /// No file action runs while the scan of a list runs: the photos of the view left behind are still on screen then,
    /// and the list replaces them before the action ends.
    pub(super) fn files_are_refused(&self) -> bool {
        self.list.loading.is_some()
    }

    /// What an Undo takes as shown: the list on screen, else the folder.
    pub(super) fn view_scope(&self) -> Option<ViewScope> {
        match &self.list.shown {
            Some(list) => Some(ViewScope::list(list.paths.iter().chain(&self.list.left))),
            None => self
                .current_session
                .as_ref()
                .map(|session| ViewScope::Folder(session.folder.clone())),
        }
    }

    /// The members of the shown and coming list follow moved and renamed files.
    pub(super) fn retarget_list(&mut self, moves: &PathKeyMap) {
        if moves.is_empty() {
            return;
        }
        if let Some(shown) = &self.list.shown {
            let left = shown.paths.iter().filter(|path| moves.contains_key(path));
            self.list.left.extend(left.cloned());
        }
        for list in [self.list.shown.as_mut(), self.list.loading.as_mut()]
            .into_iter()
            .flatten()
        {
            if list.paths.iter().any(|path| moves.contains_key(path)) {
                list.paths = list
                    .paths
                    .iter()
                    .map(|path| moves.get(path).unwrap_or(path).clone())
                    .collect();
            }
        }
    }

    /// Whether the list on screen has one of `paths`. Its members already follow what an Undo moved back.
    pub(super) fn shown_list_holds(&self, paths: &[String]) -> bool {
        self.list.shown.as_ref().is_some_and(|list| {
            let listed = ViewScope::list(list.paths.iter());
            paths.iter().any(|path| listed.contains(path))
        })
    }

    /// The list `id` is the one on screen, perhaps read again since.
    pub(super) fn shows_list(&self, id: Option<&(ListOf, String)>) -> bool {
        id.is_some_and(|(of, name)| self.list.shown.as_ref().is_some_and(|list| list.is(*of, name)))
    }

    /// Reads the files of the shown list from disk again; the photo on screen stays.
    pub(super) fn read_shown_list_again(&mut self) -> ChangeSet {
        let Some(list) = self.list.shown.clone() else {
            return ChangeSet::default();
        };
        let current = self.catalog.current().map(|entry| entry.path().to_owned());
        self.load_photo_list(list, current.as_deref())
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
            kind: ListKind::Collection,
        };
        self.load_photo_list(list, None)
    }

    /// Reads the shown list again: with the members the collection has now, or by its search.
    pub fn run_list_again(&mut self) -> ChangeSet {
        if self.is_closed {
            return ChangeSet::default();
        }
        let Some(mut list) = self.list.shown.clone() else {
            return ChangeSet::default();
        };
        if list.of() == ListOf::Search {
            return self.run_search_again(&list.name);
        }
        if let ListOf::Person(id) = list.of() {
            let current = self.catalog.current().map(|entry| entry.path().to_owned());
            return self.show_person_at(id, current);
        }
        if let Some(paths) = self.collections.paths_of(&list.name) {
            list.paths = paths;
        }
        let current = self.catalog.current().map(|entry| entry.path().to_owned());
        self.load_photo_list(list, current.as_deref())
    }

    /// Opens `list`, or says why not.
    pub(super) fn load_photo_list(&mut self, list: PhotoList, initial_path: Option<&str>) -> ChangeSet {
        self.open_requests += 1;
        self.load_requested_list(list, initial_path, self.open_requests)
    }

    /// The same for a list asked for as the open request `number`: a folder asked for later still replaces it.
    pub(super) fn load_requested_list(
        &mut self,
        list: PhotoList,
        initial_path: Option<&str>,
        number: u64,
    ) -> ChangeSet {
        let count = list.paths.len();
        // The files of a search result may be more than its photos, which its search has counted.
        if count == 0 || (list.of() != ListOf::Search && count > MAX_LIST_PHOTOS) {
            let title = self.title_of(&list);
            let code = self.language();
            let text = if count == 0 {
                workspace_texts::list_empty(&code, &title, &ListReport::default())
            } else {
                workspace_texts::list_too_long(&code, &title, count, MAX_LIST_PHOTOS)
            };
            return self.set_failure_status(&text);
        }
        // The action would end on a list, which allows none.
        if self.is_file_action_in_progress() {
            return self.show_operation_busy();
        }
        // The title of a load can reach the log: the name of a person must not.
        let title = match list.kind {
            ListKind::Person { .. } => face_texts::panel(&self.language()),
            _ => self.title_of(&list),
        };
        let source = CatalogSource::List {
            title,
            paths: Arc::clone(&list.paths),
        };
        self.flush_library_follow();
        let result = self.start_source_load(&source, initial_path, OpenPurpose::List, number);
        // After the load started: a load forgets the list that was on its way.
        self.list.loading = Some(list);
        result
    }

    /// Back to the folder shown before the list. A search over the library can be run with no folder open: then the
    /// folder of the current photo is opened, and a list that is not on screen yet is given up.
    pub fn leave_list_view(&mut self) -> ChangeSet {
        let mut result = self.cancel_library_search();
        if self.list.asked().is_none() {
            return result;
        }
        if let Some(folder) = self.shown_folder.clone() {
            result.merge(self.open_folder_of_list(&folder, None));
            return result;
        }
        let current = self
            .list
            .shown
            .as_ref()
            .and_then(|_| self.catalog.current())
            .map(|entry| entry.path().to_owned());
        result.merge(match current.as_deref().and_then(get_directory_name) {
            Some(folder) => self.open_folder_of_list(&folder, current.as_deref()),
            None => self.abandon_list_load(),
        });
        result
    }

    /// Ends the scan of a list that is still read; what is on screen stays.
    fn abandon_list_load(&mut self) -> ChangeSet {
        if self.list.loading.take().is_none() {
            return ChangeSet::default();
        }
        self.folder_coordinator.abandon_list();
        let mut result = ChangeSet::default();
        if let Some(open) = self.pending_open.take() {
            let epoch = open.epoch;
            result.merge(self.finish_open(open, Some(epoch)));
        }
        result.merge(self.note_searches());
        result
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
        self.list.left.clear();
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
        let title = self.title_of(&list);
        let code = self.language();
        if count == 0 {
            let mut status = workspace_texts::list_empty(&code, &title, report);
            // What a search did not look at is said here: its list, which would have it in the panel, never comes.
            if let ListKind::Search(found) = &list.kind {
                status = self.with_found_notes(status, &found.view);
            }
            return self.set_failure_status(&status);
        }
        self.cancel_preload();
        // Before the first present, whose preload kick must not take the whole list.
        if let Some(preload) = &self.preload_controller {
            preload.set_window_only(true);
        }
        // No folder, no session: nothing of the list is saved between runs.
        self.current_session = None;
        let sort = match &list.kind {
            ListKind::Search(found) => found.sort,
            _ => None,
        };
        if !self.shows_list(Some(&(list.of(), list.name.clone()))) {
            self.list.left.clear();
        }
        self.list.shown = Some(list);
        if let Some(sort) = sort {
            self.sort_opened_list(sort);
        }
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
        result.merge(self.note_searches());
        result.merge(self.notify_navigation_state_changed());
        result
    }

    /// A photo taken out of the shown collection leaves the list; the position stays.
    pub(super) fn drop_left_members(&mut self) -> ChangeSet {
        let Some(list) = self.list.shown.as_ref().filter(|list| list.of() == ListOf::Collection) else {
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

    /// The header follows a renamed collection or saved filter.
    pub(super) fn follow_list_rename(&mut self, of: ListOf, from: &str, to: &str) -> ChangeSet {
        if let Some(list) = self.list.loading.as_mut()
            && list.is(of, from)
        {
            to.clone_into(&mut list.name);
        }
        let Some(list) = self.list.shown.as_mut().filter(|list| list.is(of, from)) else {
            return ChangeSet::default();
        };
        to.clone_into(&mut list.name);
        let title = self.list_title().unwrap_or_default();
        let count = i32::try_from(self.catalog.count()).unwrap_or(i32::MAX);
        let mut result = self.set_folder_text(&title, count, false);
        result.merge(self.update_folder_title(None));
        result
    }

    /// The shown, or coming, list is the one of the collection or saved filter `name`.
    pub(super) fn list_is_of(&self, of: ListOf, name: &str) -> bool {
        self.list.asked().is_some_and(|list| list.is(of, name))
    }
}
