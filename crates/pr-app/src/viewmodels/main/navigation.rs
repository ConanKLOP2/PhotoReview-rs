//! Port of `PhotoReview.App.Shared/ViewModels/MainViewModel.cs` lines 327 to 564: `ToggleCaptureGroupMemberAsync`,
//! `ToggleCompare`, `OpenFolderAsync` / `OpenFolderCoreAsync`, `FolderOwnership`, `OnFolderShown`, `OpenPathAsync`, `NextAsync`,
//! `PreviousAsync`, `FirstAsync`, `LastAsync`, `SkipAsync`, `NavigateSiblingFolderAsync`.
//!
//! Every C# `async Task` here becomes a synchronous method that returns the [`ChangeSet`] of its synchronous part. What C#
//! `await`ed comes back as a [`MainEvent`] applied by [`MainViewModel::pump`](super::state::MainViewModel::pump):
//! - `await WaitForPendingExplorerOrderAsync()` becomes a parked `Deferred` command, resumed in submission order when the folder
//!   coordinator reports `order_gate_released` (INV-9);
//! - `await ownership.BeforeOpenAsync` becomes a worker job and `MainEvent::Ownership`;
//! - `await FolderLoadTask` becomes the `PendingOpen` record, finished by the `FolderLoadStep::Finished` update;
//! - `await Task.Run(find sibling folder)` becomes a worker job and `MainEvent::SiblingFound`.
// The step commands are named like the C# members (`next`, `previous`, ...); they are inherent methods, not `Iterator::next`.
#![allow(clippy::should_implement_trait)]

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use pr_core::catalog::drag_drop::parse_with_videos;
use pr_core::catalog::types::is_video_path;
use pr_core::file_actions::journal_line::JournalDateTime;
use pr_core::instance::ownership::{FolderOpenDecision, FolderOwnership, FolderOwnershipError};
use pr_core::library::collections::QUICK_COLLECTION;
use pr_core::metadata::XmpChange;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::{get_file_name, trim_ending_directory_separator};
use pr_core::text::eq_ignore_case;
use pr_core::time::DateTimeUtc;
use pr_l10n::template::LocArg;

use super::collections::CollectionOp;
use super::state::{ChangeSet, EventStatus, MainEvent, MainViewModel};
use crate::coordinators::folder_load::state::{
    CatalogSource, FolderLoadCx, FolderLoadEvent, FolderLoadStep, FolderLoadUpdate,
};
use crate::coordinators::presenter::state::PresentRequest;
use crate::coordinators::sibling_navigator::{SiblingNavError, SiblingSearch};
use crate::input::key_id::KeyId;
use crate::input::primitives::KeyModifiers;
use crate::input::review_command::ReviewCommand;
use crate::input::shortcut_router::{ShortcutRouter, WorkspaceKeys};
use crate::localization::cull_action_texts;
use crate::localization::feature_texts::{FeatureText, text_for};
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::viewmodels::survey::{MAX_SURVEY_CELLS, MIN_SURVEY_CELLS, MarkOutcome, survey_paths};
use crate::workspace::layout::WorkspaceView;

/// C# `ArgumentException.ThrowIfNullOrWhiteSpace(folder)` of `OpenFolderCoreAsync`: the only synchronous failure of an open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenFolderError {
    /// The folder is empty or whitespace-only. Nothing happened.
    BlankFolder,
}

impl fmt::Display for OpenFolderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // The .NET message of `ArgumentException.ThrowIfNullOrWhiteSpace`.
            Self::BlankFolder => f.write_str(
                "The value cannot be an empty string or composed entirely of whitespace. (Parameter 'folder')",
            ),
        }
    }
}

impl std::error::Error for OpenFolderError {}

/// Who started an open, i.e. what the C# caller did with the `long?` epoch that `OpenFolderCoreAsync` returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenPurpose {
    /// `OpenFolderAsync`, drop, command line, pipe, folder picker: the result is ignored.
    User,
    /// An open the program issues by itself (the result of a sibling search, the reload after a settings change). Like every
    /// purpose but `User` it never supersedes a user's open and is dropped when any load started since it was requested.
    Automatic,
    /// Undo reopening the source folder (`UndoCoreAsync`): when the open loaded and no other load started since, a non-empty
    /// `error_message` of the undo is put back as the status (the reload wrote its own).
    UndoReopen {
        error_message: Option<String>,
        /// Rust-only: the folder takes the place of a list, which the status says while it is read.
        leaves_list: bool,
    },
    /// `IDuplicateCleanupSink.ReloadFolderAsync`: when the open finishes, `duplicate_controller.on_reload_finished(.., still_current)`
    /// with `still_current = epoch.is_none() || epoch == folder_load_epoch`.
    DuplicateReload,
    /// Rust-only: a collection or a search result shown across folders. It supersedes like `User`, but no folder ownership is involved.
    List,
}

/// The open whose load is running (the Rust image of `await FolderLoadTask` inside `OpenFolderCoreAsync`).
#[derive(Debug, Clone)]
pub(super) struct PendingOpen {
    /// C# `loadEpoch` of this open.
    pub epoch: i64,
    /// [`OwnershipRequest::number`] of this open (0 when nothing was loaded).
    pub number: u64,
    /// The folder as passed to the open (C# `folder`, for `ownership.AfterOpen`).
    pub folder: String,
    pub purpose: OpenPurpose,
}

/// What the ownership worker needs to hand back with its decision (C# locals `folder`, `initialPath`, `epochAtRequest`).
#[derive(Debug, Clone)]
pub struct OwnershipRequest {
    pub folder: String,
    pub initial_path: Option<String>,
    /// C# `epochAtRequest = _folderLoadEpoch` read before the negotiation. Decides every purpose but `User` (R09).
    pub epoch_at_request: i64,
    /// Order of the open requests (1, 2, ...): decides which of two negotiating requests is the later one.
    pub number: u64,
    pub purpose: OpenPurpose,
}

/// A command that C# `await`ed `WaitForPendingExplorerOrderAsync()` first and is now parked (INV-9). Resumed in submission order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Deferred {
    ToggleCaptureMember,
    /// Rust-only (L8): the `B` key behind a waiting command; its photo is the one on screen when it runs.
    ToggleQuickCollection,
    Next,
    Previous,
    First,
    Last,
    Skip,
    /// A queued file command (`commands`) whose gate turn arrived while the order was pending; the record is in
    /// `queued_file_commands[ticket]`.
    FileTurn {
        ticket: u64,
    },
    /// Rust-only (W4): `show_photo`; the photo is found by its path when it runs.
    Show {
        path: String,
        folder_epoch: i64,
    },
    /// Rust-only (W4): `step_by`.
    StepBy(i32),
    /// Rust-only (W4): the Develop module behind a waiting command. It runs after every other parked command: edit mode
    /// follows the photo, so it opens where the keys pressed after it lead too.
    ShowDevelop {
        folder_epoch: i64,
    },
    /// Rust-only (R5a): a rating, flag or label key behind a waiting command; its photo is the one on screen when it
    /// runs.
    Metadata {
        change: XmpChange,
        advance: bool,
        /// The `next_ticket` of the key press (R6).
        pressed_at: u64,
    },
}

/// Which catalog index a step command presents (the pure part of `Next` / `Previous` / `First` / `Last`).
fn step_target(command: &Deferred, current: i32, count: i32) -> i32 {
    match command {
        Deferred::Previous => (current - 1).max(0),
        Deferred::First => 0,
        Deferred::Last => count - 1,
        Deferred::StepBy(delta) => current.saturating_add(*delta).min(count - 1).max(0),
        // `Next` (and `Skip`, which advances like it): the last image stays.
        _ => (current + 1).min(count - 1),
    }
}

impl MainViewModel {
    // ---- capture group and compare ----

    /// C# `ToggleCaptureGroupMemberAsync()` (line 327). Parks when the Explorer order is pending. Then: no-op when Compare is visible
    /// or the current entry has no capture group; `current = presenter.current_presented_path() or else entry.path`; the next path is the
    /// RAW path when `current` equals the group's JPEG path (OrdinalIgnoreCase), else the JPEG path; `clock.next_interaction()`;
    /// event status cleared; `present(current_index, allow_compare: false, path_override: Some(next))`; `main.CapturePairBadge`
    /// is added (the presenter's `CURRENT_PATH` bit adds it again when the present completes).
    pub fn toggle_capture_group_member(&mut self) -> ChangeSet {
        if self.park_if_order_pending(Deferred::ToggleCaptureMember) {
            return ChangeSet::default();
        }
        self.run_deferred(Deferred::ToggleCaptureMember)
    }

    fn toggle_capture_group_member_core(&mut self) -> ChangeSet {
        if self.presenter.multi_view_visible() {
            return ChangeSet::default();
        }
        let Some(entry) = self.catalog.current() else {
            return ChangeSet::default();
        };
        let Some(group) = entry.capture_group.as_ref() else {
            return ChangeSet::default();
        };
        let current_path = self.presenter.current_presented_path().unwrap_or_else(|| entry.path());
        let next_path = if eq_ignore_case(current_path, group.jpeg_path()) {
            group.raw_path().to_owned()
        } else {
            group.jpeg_path().to_owned()
        };
        self.clock.next_interaction();
        self.clear_event_status_keep_duplicate_hint();
        let mut result = self.present_request(PresentRequest {
            index: self.catalog.current_index(),
            allow_compare: false,
            path_override: Some(next_path),
            include_capture_group_in_compare: false,
        });
        // The badge names the displayed member; do not rely on the presenter's status hook to refresh it.
        result.main.insert(super::state::MainProperty::CapturePairBadge);
        result
    }

    /// C# `ToggleCompare()` (line 343): `enable = !multi_view_visible()`; `compare.set_visible(enable)`; when `current_index >= 0`:
    /// `present(current_index, allow_compare: enable, path_override: presented_path_of_current_entry(), include_capture_group_in_compare:
    /// enable)`. Not parked by the Explorer order (as C#). The returned set holds the compare changes.
    pub fn toggle_compare(&mut self) -> ChangeSet {
        // Rust-only (C6): leaving the survey comes first.
        if self.presenter.survey().is_open() {
            return self.close_survey();
        }
        let enable = !self.presenter.multi_view_visible();
        // Rust-only (W4): View > Compare does what the key does: without a pair, two photos side by side.
        if enable
            && self.workspace_keys() != WorkspaceKeys::Off
            && self.selected_count() != MIN_SURVEY_CELLS
            && !self.current_has_compare_pair()
        {
            return self.show_two_photos();
        }
        // Rust-only (multi-select): two selected photos are compared, not the pair of the current one.
        if enable && self.selected_count() == MIN_SURVEY_CELLS {
            return self.show_view(WorkspaceView::Compare);
        }
        let mut result = ChangeSet {
            compare: self.presenter.compare_mut().set_visible(enable),
            ..ChangeSet::default()
        };
        if self.catalog.current_index() >= 0 {
            // The presented path can be stale (catalog changed since); `present` rejects an override that is not a member of the
            // selected entry, so it is only passed when it really belongs to the current index.
            let path_override = self.presented_path_of_current_entry();
            result.merge(self.present_request(PresentRequest {
                index: self.catalog.current_index(),
                allow_compare: enable,
                path_override,
                include_capture_group_in_compare: enable,
            }));
        }
        self.slideshow_view_changed(&mut result);
        result
    }

    // ---- survey (Rust-only, C6; the keys and texts are C8) ----

    /// Marks the photo on screen (the selected cell of Compare) for the next survey, or takes the mark away.
    /// Refused when the window is closed, the survey is open, there is no photo, or keys that will change the photo
    /// still wait.
    pub fn toggle_survey_mark(&mut self) -> MarkOutcome {
        if self.is_closed || self.presenter.survey().is_open() || !self.deferred.is_empty() {
            return MarkOutcome::Refused;
        }
        let Some(source) = self.action_source() else {
            return MarkOutcome::Refused;
        };
        let Ok(index) = usize::try_from(self.catalog.index_of(&source)) else {
            return MarkOutcome::Refused;
        };
        self.mark_index(index)
    }

    /// Marks or unmarks the entry at `index`.
    fn mark_index(&mut self, index: usize) -> MarkOutcome {
        let path = self.catalog.path_at(index).to_owned();
        if !self.survey_marks.contains(&path) && self.survey_marks.paths().len() >= MAX_SURVEY_CELLS {
            // Marks of photos that are gone (not merely filtered out) must not keep new ones out.
            let gone: Vec<String> = self
                .survey_marks
                .paths()
                .iter()
                .filter(|marked| !self.is_listed_photo(marked))
                .cloned()
                .collect();
            self.survey_marks
                .retain(|marked| !gone.iter().any(|lost| lost == marked));
        }
        self.survey_marks.toggle(&path)
    }

    /// `marked` is the path of a photo of the folder, shown or hidden. The other file of a capture pair is not.
    fn is_listed_photo(&self, marked: &str) -> bool {
        (0..self.catalog.count()).any(|at| eq_ignore_case(self.catalog.path_at(at), marked))
            || self
                .catalog
                .hidden_entries()
                .iter()
                .any(|entry| eq_ignore_case(entry.path(), marked))
    }

    /// Rust-only (W4): Ctrl+click on a grid or filmstrip cell. `path` and `folder_epoch` are those of the cell.
    /// Nothing happens for another folder load, a photo that left, in the survey, or while keys wait.
    pub fn toggle_survey_mark_of(&mut self, path: &str, folder_epoch: i64) -> ChangeSet {
        if folder_epoch != self.folder_load_epoch
            || self.is_closed
            || self.presenter.survey().is_open()
            || !self.deferred.is_empty()
        {
            return ChangeSet::default();
        }
        let Ok(index) = usize::try_from(self.catalog.index_of(path)) else {
            return ChangeSet::default();
        };
        let outcome = self.mark_index(index);
        let mut result = self.show_mark_outcome(outcome);
        result.workspace = outcome != MarkOutcome::Refused;
        result
    }

    /// Opens the survey: the marked photos (two or more), else the current one and the ones after it. Nothing happens
    /// with fewer than two photos, or while the Explorer order, keys or a file action are pending.
    pub fn open_survey(&mut self) -> ChangeSet {
        let presented = self.presented_path_of_current_entry();
        let paths = self.survey_candidates(presented.as_deref());
        self.open_survey_with(paths)
    }

    /// The photos a survey takes now: the selected ones when they fit in it, else the marked ones or the current one
    /// and the ones after it.
    pub(super) fn survey_candidates(&self, presented: Option<&str>) -> Vec<String> {
        if (MIN_SURVEY_CELLS..=MAX_SURVEY_CELLS).contains(&self.selected_count()) {
            // Rust-only: the survey never shows a video.
            let mut photos = self.selected_photos();
            photos.retain(|path| !is_video_path(path));
            if photos.len() < MIN_SURVEY_CELLS {
                photos.clear();
            }
            photos
        } else {
            survey_paths(&self.catalog, &self.survey_marks, presented)
        }
    }

    /// Opens a survey of `paths`, the current photo selected when it is one of them.
    pub(super) fn open_survey_with(&mut self, paths: Vec<String>) -> ChangeSet {
        if self.is_closed
            || self.presenter.survey().is_open()
            || self.folder_coordinator.pending_order()
            || !self.deferred.is_empty()
            || self.file_action_gate.is_held()
            || !self.queued_file_commands.is_empty()
        {
            return ChangeSet::default();
        }
        let current = self.catalog.current_index();
        let Some(selected) = paths
            .iter()
            .find(|path| self.catalog.index_of(path) == current)
            .or_else(|| paths.first())
            .cloned()
        else {
            return ChangeSet::default();
        };
        self.clock.next_interaction();
        self.clear_event_status_keep_duplicate_hint();
        // Rust-only (W4): a survey, not the two-photo view, until the latter says otherwise.
        self.workspace.compare_by_survey = false;
        let changes = self.with_presenter(|presenter, env| presenter.open_survey(env, paths, &selected));
        self.finish_presenter_call(changes)
    }

    /// The mark key: [`toggle_survey_mark`](Self::toggle_survey_mark) and a status line that says what happened.
    pub fn mark_for_survey(&mut self) -> ChangeSet {
        if self.basic_mode() {
            return ChangeSet::default();
        }
        let outcome = self.toggle_survey_mark();
        self.show_mark_outcome(outcome)
    }

    /// The status line of a mark.
    fn show_mark_outcome(&mut self, outcome: MarkOutcome) -> ChangeSet {
        let sentence = match outcome {
            MarkOutcome::Marked => FeatureText::SurveyMarked {
                count: self.live_survey_marks(),
            },
            MarkOutcome::Unmarked => FeatureText::SurveyUnmarked {
                count: self.live_survey_marks(),
            },
            MarkOutcome::Full => FeatureText::SurveyMarksFull,
            MarkOutcome::Refused => return ChangeSet::default(),
        };
        self.show_survey_text(sentence)
    }

    /// The marks of photos still in the catalog (a filtered-out one counts). The others are kept for an Undo.
    fn live_survey_marks(&self) -> usize {
        self.survey_marks
            .paths()
            .iter()
            .filter(|marked| self.is_listed_photo(marked))
            .count()
    }

    /// The survey key: closes the open survey, else opens one and says why it cannot when the reason lasts (a file
    /// action, fewer than two photos).
    pub fn toggle_survey(&mut self) -> ChangeSet {
        if self.basic_mode() {
            return ChangeSet::default();
        }
        if self.presenter.survey().is_open() {
            return self.close_survey();
        }
        if self.is_closed {
            return ChangeSet::default();
        }
        if self.file_action_gate.is_held() || !self.queued_file_commands.is_empty() {
            return self.show_operation_busy();
        }
        if self.survey_candidates(None).is_empty() {
            return self.show_survey_needs_two();
        }
        let mut result = self.open_survey();
        self.slideshow_view_changed(&mut result);
        result
    }

    /// The status line for fewer than two photos; it names the mark key only while that key marks.
    pub(super) fn show_survey_needs_two(&mut self) -> ChangeSet {
        let settings = self.settings();
        let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
        let routed = router.try_resolve(KeyId::S, KeyId::NONE, KeyModifiers::NONE, self.route_state());
        let mark_key = routed == Some(ReviewCommand::MARK_FOR_SURVEY);
        self.show_survey_text(FeatureText::SurveyNeedsTwo { mark_key })
    }

    fn show_survey_text(&mut self, sentence: FeatureText<'_>) -> ChangeSet {
        let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), sentence));
        self.set_status_text(&text)
    }

    /// Selects the cell `index` of the survey; it becomes the current photo.
    pub fn survey_select(&mut self, index: usize) -> ChangeSet {
        let survey = self.presenter.survey();
        if index >= survey.cells().len() || index == survey.selected_index() {
            return ChangeSet::default();
        }
        self.clock.next_interaction();
        self.clear_event_status_keep_duplicate_hint();
        let changes = self.with_presenter(|presenter, env| presenter.survey_select(env, index));
        self.finish_presenter_call(changes)
    }

    /// Moves the survey selection by `delta` cells, stopping at the first and last one.
    pub fn survey_step(&mut self, delta: i32) -> ChangeSet {
        let survey = self.presenter.survey();
        let Some(last) = survey.cells().len().checked_sub(1) else {
            return ChangeSet::default();
        };
        let step = usize::try_from(delta.unsigned_abs()).unwrap_or(usize::MAX);
        let target = if delta < 0 {
            survey.selected_index().saturating_sub(step)
        } else {
            survey.selected_index().saturating_add(step).min(last)
        };
        self.survey_select(target)
    }

    /// Takes the selected cell out of the survey and takes its mark away; no file changes. With one cell left the
    /// survey closes on it.
    pub fn survey_drop(&mut self) -> ChangeSet {
        if !self.presenter.survey().is_open() {
            return ChangeSet::default();
        }
        self.clock.next_interaction();
        self.clear_event_status_keep_duplicate_hint();
        let (dropped, changes) = self.with_presenter(|presenter, env| presenter.survey_drop_selected(env));
        let mut result = self.finish_presenter_call(changes);
        if let Some(path) = dropped {
            // The cell may show the other member of the entry the mark names.
            if let Ok(index) = usize::try_from(self.catalog.index_of(&path)) {
                let entry_path = self.catalog.path_at(index).to_owned();
                self.survey_marks.remove(&entry_path);
            }
            self.survey_marks.remove(&path);
        }
        if self.presenter.survey().cells().len() < MIN_SURVEY_CELLS {
            result.merge(self.close_survey());
        }
        result
    }

    /// The catalog lost files (not the current one) while a survey may be open: their cells go. When the selected cell
    /// is among them the survey ends on the current photo, never on another cell; with one cell left it closes on it.
    pub(super) fn drop_unlisted_survey_cells(&mut self) -> ChangeSet {
        if !self.presenter.survey().is_open() {
            return ChangeSet::default();
        }
        let (selected_kept, changes) = self.with_presenter(|presenter, env| presenter.survey_remove_unlisted(env));
        let mut result = self.finish_presenter_call(changes);
        if !selected_kept {
            result.merge(self.present_request(PresentRequest::new(self.catalog.current_index())));
        } else if self.presenter.survey().cells().len() < MIN_SURVEY_CELLS {
            result.merge(self.close_survey());
        }
        result
    }

    /// Leaves the survey and presents the selected photo (the current one when that cell is gone).
    pub fn close_survey(&mut self) -> ChangeSet {
        if !self.presenter.survey().is_open() {
            return ChangeSet::default();
        }
        self.clock.next_interaction();
        self.clear_event_status_keep_duplicate_hint();
        self.leave_survey()
    }

    /// The photo of a cell left the list by a Move or Recycle (C7): the cell goes and the rest stay on screen, before
    /// the file operation is over. With one cell left the survey closes on it.
    pub(super) fn keep_survey_after_removal(&mut self) -> ChangeSet {
        let changes = self.with_presenter(|presenter, env| presenter.survey_remove_acted(env));
        if let Some(preload) = &self.preload_controller {
            preload.catalog_changed(&self.catalog);
        }
        let mut result = self.finish_presenter_call(changes);
        if self.presenter.survey().cells().len() < MIN_SURVEY_CELLS {
            // Not `close_survey`: like any file action, this keeps the status warnings.
            result.merge(self.leave_survey());
        }
        result
    }

    /// Presents the selected cell, or the current photo, in place of the survey. Works with no cells left too.
    fn leave_survey(&mut self) -> ChangeSet {
        let selected = self.presenter.survey().selected_path().map(str::to_owned);
        let mut index = selected.as_deref().map_or(-1, |path| self.catalog.index_of(path));
        let mut path_override = None;
        match (selected, usize::try_from(index)) {
            (Some(path), Ok(slot)) => {
                if !eq_ignore_case(&path, self.catalog.path_at(slot)) {
                    path_override = Some(path);
                }
            }
            _ => index = self.catalog.current_index(),
        }
        if index < 0 {
            let changes =
                self.with_presenter(crate::coordinators::presenter::state::ImagePresenter::clear_presentation);
            return self.finish_presenter_call(changes);
        }
        let mut result = self.present_request(PresentRequest {
            index,
            allow_compare: true,
            path_override,
            include_capture_group_in_compare: false,
        });
        result.main.insert(super::state::MainProperty::CapturePairBadge);
        result
    }

    // ---- opening folders ----

    /// C# `OpenFolderAsync(folder, initialPath = null)` (line 378) = `OpenFolderCoreAsync(.., requiredEpoch: null)`.
    /// `Err(BlankFolder)` for an empty or whitespace-only folder (before anything else, even when the window is closed).
    pub fn open_folder(&mut self, folder: &str, initial_path: Option<&str>) -> Result<ChangeSet, OpenFolderError> {
        self.open_folder_core(folder, initial_path, None, OpenPurpose::User)
    }

    /// C# `OpenFolderCoreAsync(folder, initialPath, requiredEpoch)` (line 385), with the caller's follow-up carried in `purpose`.
    /// Order: (1) blank folder -> `Err`; (2) `is_closed` -> the open completes at once with `None` (no ownership call, no load);
    /// (3) `required_epoch` set and different from `folder_load_epoch` -> completes with `None`; (4) no ownership -> `start_load`;
    /// (5) with ownership: a worker job calls `before_open(folder, initial_path, none)` and sends `MainEvent::Ownership`
    /// (`epoch_at_request` read first). "Completes with `None`" runs the `purpose` follow-up with `epoch = None` (see
    /// [`finish_open`](Self::finish_open)).
    pub(super) fn open_folder_core(
        &mut self,
        folder: &str,
        initial_path: Option<&str>,
        required_epoch: Option<i64>,
        purpose: OpenPurpose,
    ) -> Result<ChangeSet, OpenFolderError> {
        if folder.trim().is_empty() {
            return Err(OpenFolderError::BlankFolder);
        }
        // A forwarded open, drop or undo that reaches a window already closed is dropped.
        if self.is_closed {
            return Ok(self.complete_without_load(folder, purpose));
        }
        if required_epoch.is_some_and(|required| required != self.folder_load_epoch) {
            return Ok(self.complete_without_load(folder, purpose));
        }
        self.flush_library_follow();
        self.open_requests += 1;
        let number = self.open_requests;
        if purpose == OpenPurpose::User {
            folder.clone_into(&mut self.latest_user_open);
        }
        let Some(ownership) = self.folder_ownership.clone() else {
            return Ok(self.start_load(folder, initial_path, purpose, number));
        };
        // R14: read BEFORE the negotiation is submitted, compared with `!=` when it comes back.
        let request = OwnershipRequest {
            folder: folder.to_owned(),
            initial_path: initial_path.map(str::to_owned),
            epoch_at_request: self.folder_load_epoch,
            number,
            purpose,
        };
        let inbox = self.inbox.clone();
        self.pending_worker_jobs += 1;
        self.pending_ownerships += 1;
        // `before_open` can block on a named pipe: it runs on a worker, never on the UI thread.
        self.runner.run(
            "folder-ownership",
            Box::new(move || {
                let result = catch_unwind(AssertUnwindSafe(|| {
                    ownership.before_open(&request.folder, request.initial_path.as_deref(), &CancelToken::none())
                }))
                .unwrap_or(Err(FolderOwnershipError::Canceled));
                inbox.send(MainEvent::Ownership { request, result });
            }),
        );
        Ok(ChangeSet::default())
    }

    /// Continuation after the ownership negotiation (C# lines 399 to 419), UI thread. A worker `Err` (canceled / invalid folder) is
    /// logged and completes the open with `None`.
    ///
    /// C# `BeforeOpenAsync` usually completes synchronously, so there a later request loads after (and over) an earlier one. Here
    /// both negotiate on workers and their epochs are equal, so for a `User` open "superseded" is decided by the request numbers:
    /// a `Proceed` is dropped when a LATER `User` request already loaded; a refusal writes no status when any later request
    /// already loaded. An older load never supersedes a later request. Every other purpose keeps the C# epoch rule (R09): any load
    /// since the request supersedes it, and its own load never supersedes a user's request (in C# the user's open has already
    /// loaded when the program issues its own).
    /// A refusal / forward status is also remembered (`open_notice`): a load of an EARLIER request writes it again when it
    /// finishes, as in C# where that load ran first. Not when that load left its own message, and not after the user navigated.
    /// - `is_closed`, or (superseded and `Proceed`): when `Proceed`, `ownership.after_open(folder, shown_folder)` (the AfterOpen
    ///   contract of a granted open); the open completes with `None`, except that a superseded `DuplicateReload` is dropped
    ///   (`on_duplicate_reload_dropped`: the batch result is shown late, never as the new folder's own status, and failed files are
    ///   still listed in the error dialog);
    /// - not `Proceed`: when superseded complete with `None` (the newer open owns the status line); else the event status becomes
    ///   `status.folderOpenedInOtherWindow` (`ForwardedToOtherInstance`) or `status.folderOpenInOtherWindowNoResponse` (`OwnedByOtherInstance`)
    ///   with `{folder}` = the folder's last path segment, `notify_navigation_state_changed()`, complete with `None`;
    /// - `Proceed` and not superseded: `start_load`.
    pub(super) fn on_ownership_decided(
        &mut self,
        request: OwnershipRequest,
        result: Result<FolderOpenDecision, FolderOwnershipError>,
    ) -> ChangeSet {
        self.pending_worker_jobs = self.pending_worker_jobs.saturating_sub(1);
        self.pending_ownerships = self.pending_ownerships.saturating_sub(1);
        let OwnershipRequest {
            folder,
            initial_path,
            epoch_at_request,
            number,
            purpose,
        } = request;
        let decision = match result {
            Ok(decision) => decision,
            Err(error) => {
                self.log.error("The folder ownership check failed", Some(&error));
                return self.complete_without_load(&folder, purpose);
            }
        };
        let proceed = decision == FolderOpenDecision::Proceed;
        let superseded = if purpose != OpenPurpose::User {
            epoch_at_request != self.folder_load_epoch
        } else if proceed {
            self.newest_loaded_open > number
        } else {
            self.newest_loaded_request > number
        };
        if self.is_closed || (superseded && proceed) {
            // The window closed (or the user opened another folder, R09) while ownership was being negotiated: do not load.
            // Keep the AfterOpen contract for a granted open.
            if proceed {
                self.after_open(&folder);
            }
            if !self.is_closed && purpose == OpenPurpose::DuplicateReload {
                return self.on_duplicate_reload_dropped();
            }
            return self.complete_without_load(&folder, purpose);
        }
        if !proceed {
            if superseded {
                // The newer open owns the status line.
                return self.complete_without_load(&folder, purpose);
            }
            let name = get_file_name(trim_ending_directory_separator(&folder)).to_owned();
            let key = if decision == FolderOpenDecision::ForwardedToOtherInstance {
                "status.folderOpenedInOtherWindow"
            } else {
                "status.folderOpenInOtherWindowNoResponse"
            };
            let text = self.with_ctx(|ctx| {
                ctx.texts
                    .format_with(key, &[LocArg::new("folder", name.as_str())], ctx.numbers)
            });
            // No answer from the other window is a failure; a forwarded open is not.
            let notice = if decision == FolderOpenDecision::ForwardedToOtherInstance {
                EventStatus::info(text)
            } else {
                EventStatus::failure(text)
            };
            let mut changes = if notice.failed {
                self.set_failure_status(&notice.text)
            } else {
                self.set_status_text(&notice.text)
            };
            self.open_notice = Some((number, notice));
            changes.merge(self.notify_navigation_state_changed());
            changes.merge(self.complete_without_load(&folder, purpose));
            return changes;
        }
        self.start_load(&folder, initial_path.as_deref(), purpose, number)
    }

    /// C# lines 421 to 436: `folder_load_epoch += 1` (this is the open's epoch), event status cleared, `presenter.reset_file_identity()`,
    /// then `folder_coordinator.load(cx, folder, initial_path)` (the coordinator supersedes the previous load: a previous
    /// `pending_open` completes right after this call, as `None`-less "finished"). A `FolderLoadError` from `load` is logged and the
    /// open completes with `None`. The recorded sink calls are replayed (`apply_sink_actions`). A `Finished` step completes the
    /// open now with `Some(epoch)`; `Pending` stores the [`PendingOpen`].
    pub(super) fn start_load(
        &mut self,
        folder: &str,
        initial_path: Option<&str>,
        purpose: OpenPurpose,
        number: u64,
    ) -> ChangeSet {
        self.start_source_load(&CatalogSource::Folder(folder.to_owned()), initial_path, purpose, number)
    }

    /// [`start_load`](Self::start_load) for a folder or a list; the title of a list stands where the folder does.
    pub(super) fn start_source_load(
        &mut self,
        source: &CatalogSource,
        initial_path: Option<&str>,
        purpose: OpenPurpose,
        number: u64,
    ) -> ChangeSet {
        let folder = match source {
            CatalogSource::Folder(folder) => folder.as_str(),
            CatalogSource::List { title, .. } => title.as_str(),
        };
        // Rust-only: each load decides anew, so an open by name that never loaded does not reach the next folder.
        let named = self.features.kept_view.named_photo.take();
        self.features.kept_view.opened_by_name = named.is_some() && named.as_deref() == initial_path;
        // A list that was on its way is superseded by any load.
        self.list.loading = None;
        // Rust-only (R5a): the keys behind a file command that waits for writes are for the folder being left, where
        // that command will not run.
        if self.file_turn_waiting() {
            self.deferred.clear();
        }
        // Rust-only (C6): the marks and the survey belong to the folder being left. Closing first keeps a photo on
        // screen when the new scan fails.
        self.survey_marks.clear();
        // Rust-only (W4): a wait for Develop was for a photo of the folder being left. The grid stays.
        self.forget_develop_wish();
        // Rust-only (E4): the edit of the photo being left is saved.
        let mut unfiltered = self.leave_edit_mode();
        unfiltered.merge(self.close_survey());
        // Rust-only (L5): a folder open or reload drops the filter and the values read. The photos are all shown again
        // at once: the old list stays when the scan fails.
        unfiltered.merge(self.clear_library_view());
        self.library.reset();
        // Rust-only: the runs found belong to the folder being left.
        self.bursts.reset();
        self.features_source_left();
        self.video_load_started(folder, initial_path);
        // Rust-only: a photo asked for by name opens the stack that folds it away.
        self.features.stacks.opened_by(initial_path);
        // Rust-only (L8): another window may have changed the collections.
        self.queue_collection_op(CollectionOp::Load);
        self.folder_load_epoch += 1;
        let epoch = self.folder_load_epoch;
        // Rust-only (R5a): sets the keys pressed from here on apart from the older ones.
        self.next_ticket += 1;
        self.load_first_ticket = self.next_ticket;
        self.newest_loaded_request = self.newest_loaded_request.max(number);
        if matches!(purpose, OpenPurpose::User | OpenPurpose::List) {
            self.newest_loaded_open = self.newest_loaded_open.max(number);
        }
        self.event_status = EventStatus::default();
        self.folder_open_error.clear(); // The sticky failure ends when the next open starts
        // feat/image-crossfade: the new folder's first image must never fade in from whatever the previous folder left on screen.
        self.presenter.reset_file_identity();
        // The coordinator supersedes the active load inside `load`: no `Finished` ever arrives for it, so its open ends here.
        let superseded = self.pending_open.take();
        let open = PendingOpen {
            epoch,
            number,
            folder: folder.to_owned(),
            purpose,
        };
        let loaded = {
            let mut cx = FolderLoadCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            self.folder_coordinator.load_source(&mut cx, source, initial_path)
        };
        let mut result = unfiltered;
        let finished_now = match loaded {
            Ok(update) => {
                let finished = update.step == FolderLoadStep::Finished;
                if !finished {
                    self.pending_open = Some(open.clone());
                }
                result.merge(self.apply_sink_actions());
                result.merge(self.resume_deferred(update));
                // Rust-only: said here, after any ownership negotiation and before the folder replaces the list.
                if !finished && matches!(open.purpose, OpenPurpose::UndoReopen { leaves_list: true, .. }) {
                    let text = workspace_texts::text_for(&self.language(), WorkspaceText::UndoLeavesList);
                    result.merge(self.set_status_text(&text));
                }
                finished
            }
            Err(error) => {
                self.log.error("The folder load could not start", Some(&error));
                result.merge(self.apply_sink_actions());
                // The C# `finally` still runs for a load task that faulted at once.
                if open.purpose != OpenPurpose::List {
                    self.after_open(&open.folder);
                }
                result.merge(self.finish_open(open.clone(), None));
                false
            }
        };
        if finished_now {
            result.merge(self.finish_open(open, Some(epoch)));
        }
        if let Some(old) = superseded {
            let old_epoch = old.epoch;
            result.merge(self.finish_open(old, Some(old_epoch)));
        }
        result
    }

    /// The open ended before any load started (closed window, `required_epoch` mismatch, forwarded, refused, superseded while
    /// negotiating, ownership error): only the `purpose` follow-up runs, with `epoch = None`.
    fn complete_without_load(&mut self, folder: &str, purpose: OpenPurpose) -> ChangeSet {
        self.finish_open(
            PendingOpen {
                epoch: 0,
                number: 0,
                folder: folder.to_owned(),
                purpose,
            },
            None,
        )
    }

    /// C# `ownership?.AfterOpen(folder, _shownFolder)`.
    fn after_open(&self, folder: &str) {
        if let Some(ownership) = &self.folder_ownership {
            ownership.after_open(folder, self.shown_folder.as_deref());
        }
    }

    /// C# `finally { ownership?.AfterOpen(folder, _shownFolder) }`, then `NotifyNavigationStateChanged()`, then (for the load that
    /// is still the current one) the `open_notice` of a later request is written again, once and only when there is neither an event
    /// text nor a `folder_open_error` (empty folder, failed load), then the `purpose`
    /// follow-up: `User` and `Automatic` nothing; `UndoReopen`: `epoch == Some(folder_load_epoch)` and a non-empty `error_message` -> the event status is
    /// set to it; `DuplicateReload`: `duplicate_controller.on_reload_finished(cx, epoch.is_none() || epoch == Some(folder_load_epoch))`.
    /// `epoch` is `None` when nothing was loaded (closed window, forwarded, refused, superseded while negotiating): then neither the
    /// `finally` nor the notification of a started load runs, only the follow-up.
    pub(super) fn finish_open(&mut self, open: PendingOpen, epoch: Option<i64>) -> ChangeSet {
        let mut result = ChangeSet::default();
        if epoch.is_some() {
            if open.purpose != OpenPurpose::List {
                self.after_open(&open.folder);
            }
            result.merge(self.notify_navigation_state_changed());
        }
        if epoch == Some(self.folder_load_epoch)
            && let Some((_, notice)) = self.open_notice.take_if(|(number, _)| *number > open.number)
            && self.event_status.text.is_empty()
            && self.folder_open_error.is_empty()
        {
            result.merge(if notice.failed {
                self.set_failure_status(&notice.text)
            } else {
                self.set_status_text(&notice.text)
            });
        }
        match open.purpose {
            OpenPurpose::User => result.merge(self.fall_back_from_classic_list()),
            OpenPurpose::Automatic => {}
            OpenPurpose::List => {
                // A scan that was canceled never reports its list.
                if epoch == Some(self.folder_load_epoch) {
                    self.list.loading = None;
                    // A collection may have changed while the scan ran.
                    result.merge(self.drop_left_members());
                    // Classic may have been refused the photo's folder while this scan ran.
                    result.merge(self.fall_back_from_classic_list());
                }
            }
            OpenPurpose::UndoReopen { error_message, .. } => {
                result.merge(self.on_undo_reopen_finished(epoch, error_message));
            }
            OpenPurpose::DuplicateReload => {
                let still_current = epoch.is_none() || epoch == Some(self.folder_load_epoch);
                result.merge(self.on_duplicate_reload_finished(still_current));
            }
        }
        result
    }

    /// Delivers a folder-load worker event: `folder_coordinator.handle_event(cx, event)`, replays the recorded sink calls, finishes
    /// the [`PendingOpen`] on `FolderLoadStep::Finished`, and resumes the deferred commands when `order_gate_released` is set.
    pub(super) fn handle_folder_event(&mut self, event: FolderLoadEvent) -> ChangeSet {
        let update = {
            let mut cx = FolderLoadCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            self.folder_coordinator.handle_event(&mut cx, event)
        };
        let mut result = self.apply_sink_actions();
        if update.step == FolderLoadStep::Finished {
            if let Some(open) = self.pending_open.take() {
                let epoch = open.epoch;
                result.merge(self.finish_open(open, Some(epoch)));
            }
        }
        result.merge(self.resume_deferred(update));
        result
    }

    /// Releases the Explorer-order gate effect of an update (`update.order_gate_released`): [`run_parked`](Self::run_parked).
    pub(super) fn resume_deferred(&mut self, update: FolderLoadUpdate) -> ChangeSet {
        if !update.order_gate_released {
            return ChangeSet::default();
        }
        self.run_parked()
    }

    /// Runs the parked commands in submission order. It stops, keeping the rest (new keys line up behind them), when a
    /// newer load waits for its Explorer order or (Rust-only, R5a) a file command waits for rating writes; the report
    /// of those writes calls this again.
    pub(super) fn run_parked(&mut self) -> ChangeSet {
        let mut result = ChangeSet::default();
        while let Some((pressed_at, command)) = self.deferred.pop_front() {
            if self.folder_coordinator.pending_order() || self.file_turn_waiting() {
                // The command waits at the front (submission order).
                self.deferred.push_front((pressed_at, command));
                break;
            }
            // Rust-only (R5a): a file command pressed before this key still waits for the gate and would now run after
            // it, on another photo or on a changed one. A `FileTurn` is such a command itself and holds its turn.
            if !matches!(command, Deferred::FileTurn { .. }) && self.file_command_queued_before(pressed_at) {
                result.merge(self.show_action_not_run());
                continue;
            }
            // Rust-only (W4): see `Deferred::ShowDevelop`. There is one at most, so the loop ends.
            if matches!(command, Deferred::ShowDevelop { .. }) && !self.deferred.is_empty() {
                self.deferred.push_back((pressed_at, command));
                continue;
            }
            result.merge(self.run_deferred(command));
        }
        // Rust-only (W4): Develop may have waited for these keys.
        result.merge(self.sync_develop_intent());
        // Rust-only (R5a): a parked key that changed nothing leaves no write whose report would let a close go on.
        self.show_close_failures();
        self.release_idle_waiters();
        result
    }

    /// Parks `command` and returns true when `folder_coordinator.pending_order()` (C# `WaitForPendingExplorerOrderAsync` would
    /// await). Completes synchronously (returns false) when nothing is pending, as C#. A command submitted while others are parked
    /// queues behind them (FIFO), even when the order was settled in between.
    pub(super) fn park_if_order_pending(&mut self, command: Deferred) -> bool {
        if self.folder_coordinator.pending_order() || !self.deferred.is_empty() {
            self.deferred.push_back((self.next_ticket, command));
            return true;
        }
        false
    }

    /// Runs one parked command (the body that follows the C# `await WaitForPendingExplorerOrderAsync()`).
    pub(super) fn run_deferred(&mut self, command: Deferred) -> ChangeSet {
        match command {
            Deferred::ToggleCaptureMember => self.toggle_capture_group_member_core(),
            Deferred::ToggleQuickCollection => self.toggle_in_collection(QUICK_COLLECTION),
            Deferred::Skip => self.skip_core(),
            Deferred::Show { path, folder_epoch } => self.show_core(&path, folder_epoch),
            Deferred::ShowDevelop { folder_epoch } => {
                if folder_epoch != self.folder_load_epoch || self.is_closed || !self.workspace_layout_on() {
                    ChangeSet::default()
                } else {
                    self.enter_develop()
                }
            }
            Deferred::FileTurn { ticket } => self.resume_file_turn(ticket),
            Deferred::Metadata {
                change,
                advance,
                pressed_at,
            } => {
                let note = advance.then(|| self.rating_note(&change)).flatten();
                if !self.submit_metadata(change, pressed_at) || !advance {
                    ChangeSet::default()
                } else {
                    self.action_note.1.clear();
                    let mut result = if self.presenter.survey().is_open() {
                        // Rust-only (C8): the next cell, as for a key that did not wait.
                        self.survey_step(1)
                    } else {
                        // Not `next()`: it would queue behind the keys that are still parked.
                        self.step_core(&Deferred::Next)
                    };
                    if let Some(note) = note {
                        result.merge(self.add_action_note(&note));
                    }
                    result
                }
            }
            step => self.step_core(&step),
        }
    }

    /// C# `FolderOwnership` getter (Q-R18).
    pub fn folder_ownership(&self) -> Option<&Arc<dyn FolderOwnership>> {
        self.folder_ownership.as_ref()
    }

    /// C# `FolderOwnership` setter: `None` = no instance checks (tests, benchmark host).
    pub fn set_folder_ownership(&mut self, ownership: Option<Arc<dyn FolderOwnership>>) {
        self.folder_ownership = ownership;
    }

    /// C# `_folderLoadEpoch` (R02): bumped each time a folder load starts.
    pub fn folder_load_epoch(&self) -> i64 {
        self.folder_load_epoch
    }

    /// C# `_shownFolder` (Q-R18): the folder whose catalog this window shows; `None` while a list is shown.
    pub fn shown_folder(&self) -> Option<&str> {
        self.shown_folder.as_deref().filter(|_| !self.is_list_view())
    }

    /// Rust-only (W12): an open of a folder other than `folder` is still on its way (a load, or the user's latest
    /// request in ownership negotiation), so the folder on screen is not what was asked for last.
    pub(crate) fn other_open_pending(&self, folder: &str) -> bool {
        self.pending_open
            .as_ref()
            .is_some_and(|open| !eq_ignore_case(&open.folder, folder))
            || (self.pending_ownerships > 0 && !eq_ignore_case(&self.latest_user_open, folder))
    }

    /// C# `OnFolderShown(folder)` (line 448): `shown_folder = folder`, `ownership.on_folder_shown(folder)`. Called by the replay of
    /// `on_catalog_ready` / `on_empty` / `on_empty_with_subfolders`.
    pub(super) fn on_folder_shown(&mut self, folder: &str) {
        self.shown_folder = Some(folder.to_owned());
        if let Some(ownership) = &self.folder_ownership {
            ownership.on_folder_shown(folder);
        }
    }

    /// C# `OpenPathAsync(path)` (line 457): a blank path does nothing. `pr_core::catalog::drag_drop::parse(Some(&[path]), raw, webp_heic,
    /// file_system)` with the CURRENT settings; invalid input sets the event status to the localized warning
    /// (`warning.catalog_key()`) and stops; a valid result with a warning first sets the status to it; then
    /// `open_folder(folder_path, initial_image_path)`. Rust-only: videos are accepted with "Show videos" on; off, a
    /// video alone is opened and its folder lists videos until another one is loaded. NOTE (C# quirk, kept): the open clears the event status when its load starts,
    /// so a warning on a valid input is visible only when the load does not start (ownership forward / refusal).
    pub fn open_path(&mut self, path: &str) -> ChangeSet {
        if path.trim().is_empty() {
            return ChangeSet::default();
        }
        let settings = self.settings();
        let paths = [path.to_owned()];
        let parse = |videos: bool| {
            parse_with_videos(
                Some(&paths),
                settings.raw_support_enabled,
                settings.webp_heic_support_enabled,
                videos,
                self.file_system.as_ref(),
            )
        };
        let listed = self.videos_shown();
        let mut input = parse(listed);
        // Rust-only: a video opened while "Show videos" is off is shown for its folder.
        let mut video_folder = None;
        if !listed && !self.basic_mode() && !input.is_valid() {
            let with_videos = parse(true);
            if with_videos.is_valid() && with_videos.initial_image_path.as_deref().is_some_and(is_video_path) {
                video_folder = with_videos.folder_path.clone();
                input = with_videos;
            }
        }
        let warning = input.warning.map(|warning| {
            let key = warning.catalog_key();
            self.with_ctx(|ctx| ctx.texts.get(key))
        });
        let mut result = ChangeSet::default();
        let folder_path = match input.folder_path.as_deref() {
            Some(folder) if input.is_valid() => folder.to_owned(),
            _ => {
                let text = warning.unwrap_or_else(|| self.with_ctx(|ctx| ctx.texts.get("status.noValidInput")));
                return self.set_failure_status(&text);
            }
        };
        if let Some(text) = warning {
            result.merge(self.set_status_text(&text));
        }
        if let Some(folder) = video_folder {
            self.video_show_in(&folder);
        }
        // Rust-only: a photo asked for by name is not filtered away by a kept filter.
        self.features.kept_view.named_photo = input.initial_image_path.clone();
        match self.open_folder(&folder_path, input.initial_image_path.as_deref()) {
            Ok(changes) => result.merge(changes),
            Err(error) => self.log.error("Could not open the dropped path", Some(&error)),
        }
        result
    }

    // ---- stepping through the catalog ----

    /// C# `NextAsync()` (line 479). Parks while the Explorer order is pending. No-op for an empty catalog. `clock.next_interaction()`;
    /// `next = min(current + 1, count - 1)`; event status cleared; `present(next)`. No explicit navigation-state notification
    /// (the presenter drives it, R05).
    pub fn next(&mut self) -> ChangeSet {
        self.step(Deferred::Next)
    }

    /// C# `PreviousAsync()` (line 498): like `next` with `max(current - 1, 0)`.
    pub fn previous(&mut self) -> ChangeSet {
        self.step(Deferred::Previous)
    }

    /// C# `FirstAsync()` (line 512): like `next`, target index 0.
    pub fn first(&mut self) -> ChangeSet {
        self.step(Deferred::First)
    }

    /// C# `LastAsync()` (line 525): like `next`, target index `count - 1`.
    pub fn last(&mut self) -> ChangeSet {
        self.step(Deferred::Last)
    }

    /// Rust-only (W4): moves `delta` photos, stopping at the first and last one (the grid's row and page keys). Parks
    /// like `next`.
    pub fn step_by(&mut self, delta: i32) -> ChangeSet {
        if delta == 0 {
            return ChangeSet::default();
        }
        self.step(Deferred::StepBy(delta))
    }

    /// Rust-only (W4): shows the photo at `path` (a click on a grid or filmstrip cell). `folder_epoch` is the load the
    /// cell was built from. It waits behind a pending Explorer order and finds the photo by its path when it runs; a
    /// stale epoch or a missing path does nothing. In the survey it selects the cell when the photo is one, else it
    /// closes the survey.
    pub fn show_photo(&mut self, path: &str, folder_epoch: i64) -> ChangeSet {
        if folder_epoch != self.folder_load_epoch || self.is_closed {
            return ChangeSet::default();
        }
        let command = Deferred::Show {
            path: path.to_owned(),
            folder_epoch,
        };
        if self.park_if_order_pending(command) {
            return ChangeSet::default();
        }
        self.show_core(path, folder_epoch)
    }

    pub(super) fn show_core(&mut self, path: &str, folder_epoch: i64) -> ChangeSet {
        if folder_epoch != self.folder_load_epoch || self.is_closed {
            return ChangeSet::default();
        }
        // Rust-only: a photo a collapsed stack folds away is shown by opening the stack.
        let mut result = ChangeSet::default();
        if self.catalog.index_of(path) < 0 {
            result = self.stacks_reveal(path);
        }
        let Ok(slot) = usize::try_from(self.catalog.index_of(path)) else {
            return result;
        };
        let Ok(index) = i32::try_from(slot) else {
            return result;
        };
        if self.presenter.survey().is_open() {
            let cell = self
                .presenter
                .survey()
                .cells()
                .iter()
                .position(|cell| eq_ignore_case(cell.path(), path));
            if let Some(cell) = cell {
                return self.survey_select(cell);
            }
            result.merge(self.close_survey());
        }
        // A member of a capture group other than the entry's own path is asked for by name.
        let path_override = (!eq_ignore_case(path, self.catalog.path_at(slot))).then(|| path.to_owned());
        self.clock.next_interaction();
        self.clear_event_status_keep_duplicate_hint();
        result.merge(self.present_request(PresentRequest {
            index,
            allow_compare: true,
            path_override,
            include_capture_group_in_compare: false,
        }));
        result
    }

    fn step(&mut self, command: Deferred) -> ChangeSet {
        if self.park_if_order_pending(command.clone()) {
            return ChangeSet::default();
        }
        self.step_core(&command)
    }

    fn step_core(&mut self, command: &Deferred) -> ChangeSet {
        let Ok(count) = i32::try_from(self.catalog.count()) else {
            return ChangeSet::default();
        };
        if count == 0 {
            return ChangeSet::default();
        }
        self.clock.next_interaction();
        let current = self.catalog.current_index();
        let target = step_target(command, current, count);
        self.clear_event_status_keep_duplicate_hint();
        if matches!(command, Deferred::StepBy(delta) if delta.unsigned_abs() > 1)
            && self.workspace_keys() == WorkspaceKeys::Grid
        {
            self.rest_preload_for_row_step();
        }
        // R05: no explicit `notify_navigation_state_changed()` -- the presenter drives it through the bridge.
        let mut result = self.present_request(PresentRequest::new(target));
        // Rust-only: a step that stayed says that the folder ends here.
        if target == current {
            let backwards = match command {
                Deferred::Previous => Some(true),
                Deferred::StepBy(delta) if delta.unsigned_abs() == 1 => Some(*delta < 0),
                Deferred::Next => Some(false),
                _ => None,
            };
            if let Some(backwards) = backwards {
                result.merge(self.note_folder_end(backwards));
            }
        }
        result
    }

    /// Rust-only (C# has none): navigation clears the event status line (C# `_statusText = string.Empty`), but while a duplicate check
    /// is hashing the line is its "Checking for duplicates... press Esc to cancel." hint, the only sign that hashing continues and
    /// that Esc cancels it, so the hint is kept instead of being replaced by the position text.
    fn clear_event_status_keep_duplicate_hint(&mut self) {
        self.action_note.1.clear();
        // The user's own navigation is what dismisses the "journal not saved" warning.
        self.journal_warning = false;
        self.open_notice = None; // and a forward / refusal message: a load that is still running does not bring it back
        if self.duplicate_controller.is_hashing() {
            self.event_status =
                EventStatus::info(self.with_ctx(crate::viewmodels::format::status::duplicate_check_running));
        } else if let Some(text) = self.export_progress_text().or_else(|| self.merge_progress_text()) {
            // Rust-only (E6): the progress of an export or a blend and its "Esc cancels" meaning stay while the user
            // moves on.
            self.event_status = EventStatus::info(text);
        } else {
            self.event_status = EventStatus::default();
        }
    }

    /// C# `SkipAsync()` (line 538). Parks while the Explorer order is pending. No-op unless `0 <= current < count`.
    /// `clock.next_interaction()`; with a session: the current path is appended to `session.skipped` unless already present
    /// (OrdinalIgnoreCase), `session.updated_utc = now (Utc)`, `persist_session()`; then `next` semantics (index
    /// `min(current + 1, count - 1)`, event status cleared, `present`).
    pub fn skip(&mut self) -> ChangeSet {
        if self.park_if_order_pending(Deferred::Skip) {
            return ChangeSet::default();
        }
        self.skip_core()
    }

    fn skip_core(&mut self) -> ChangeSet {
        let current = self.catalog.current_index();
        let Some(index) = usize::try_from(current)
            .ok()
            .filter(|index| *index < self.catalog.count())
        else {
            return ChangeSet::default();
        };
        self.clock.next_interaction();
        let current_path = self.catalog.path_at(index).to_owned();
        if let Some(session) = self.current_session.as_mut() {
            // No duplicates -- skipping the same image again must not grow the persisted session file.
            if !session
                .skipped
                .iter()
                .any(|skipped| eq_ignore_case(skipped, &current_path))
            {
                session.skipped.push(current_path);
            }
            session.updated_utc = JournalDateTime::utc(DateTimeUtc::now());
            self.persist_session();
        }
        let mut result = self.step_core(&Deferred::Next);
        // Rust-only: how many photos of the list were skipped, after what the step itself says.
        let skipped = self.skipped_listed();
        if skipped > 0 {
            let count = cull_action_texts::skipped(&self.language(), skipped);
            let said = self.event_status.clone();
            let text = if said.text.is_empty() {
                count
            } else {
                format!("{} {count}", said.text)
            };
            result.merge(if said.failed {
                self.set_failure_status(&text)
            } else {
                self.set_status_text(&text)
            });
        }
        result
    }

    /// Skipped photos that are still listed: moved and deleted ones no longer count.
    fn skipped_listed(&self) -> usize {
        self.current_session.as_ref().map_or(0, |session| {
            session
                .skipped
                .iter()
                .filter(|path| self.catalog.index_of(path) >= 0)
                .count()
        })
    }

    // ---- sibling folder ----

    /// C# `NavigateSiblingFolderAsync(direction)` (line 563) = `SiblingFolderNavigator.NavigateSiblingFolderAsync`:
    /// `sibling_navigator.begin_navigate(direction, session folder, current catalog path)` on the UI thread (`Err` for a direction
    /// other than -1 / +1, `Ok(None)` for "nothing to do"), then a worker job `find_next_image_folder(&search)` that sends
    /// `MainEvent::SiblingFound`.
    pub fn navigate_sibling_folder(&mut self, direction: i32) -> Result<ChangeSet, SiblingNavError> {
        // Rust-only: a list has no folder with siblings.
        if self.is_list_view() {
            return Ok(self.show_not_in_list());
        }
        let session_folder = self.current_session.as_ref().map(|session| session.folder.as_str());
        let current_path = self.catalog.current().map(pr_core::catalog::types::CatalogEntry::path);
        let Some(search) = self
            .sibling_navigator
            .begin_navigate(direction, session_folder, current_path)?
        else {
            return Ok(ChangeSet::default());
        };
        let navigator = Arc::clone(&self.sibling_navigator);
        let inbox = self.inbox.clone();
        self.pending_worker_jobs += 1;
        // The directory listing blocks: it runs on a worker and touches no view-model state.
        self.runner.run(
            "sibling-folder-search",
            Box::new(move || {
                let result = crate::coordinators::zoom_detail::catch_job(
                    || navigator.find_next_image_folder(&search),
                    |text| Err(SiblingNavError::Panicked(text)),
                );
                inbox.send(MainEvent::SiblingFound { search, result });
            }),
        );
        Ok(ChangeSet::default())
    }

    /// Continuation of the sibling search: `sibling_navigator.complete_navigate(&search, target, sink, ctx)`; the recorded
    /// `open_folder` / status is replayed. A worker `Err` is logged (the C# task would fault), nothing changes.
    pub(super) fn on_sibling_found(
        &mut self,
        search: SiblingSearch,
        result: Result<Option<String>, SiblingNavError>,
    ) -> ChangeSet {
        self.pending_worker_jobs = self.pending_worker_jobs.saturating_sub(1);
        let target = match result {
            Ok(target) => target,
            Err(error) => {
                self.log.error("The sibling folder search failed", Some(&error));
                return ChangeSet::default();
            }
        };
        let navigator = Arc::clone(&self.sibling_navigator);
        let format = Arc::clone(&self.format);
        let sink = &mut self.sink;
        format.with_context(&mut |ctx| {
            navigator.complete_navigate(&search, target.as_deref(), sink, ctx);
        });
        self.apply_sink_actions()
    }

    /// C# `Compare.SelectLeft()` (`CompareViewModel.SelectLeft` = `SelectedPath = LeftPath`), called by the shell on a click on the left
    /// compare cell (`ShellMainWindow.Viewing.cs` `TrySelectCompareAt`). Only the compare view model changes: the returned set holds
    /// the compare bits (`selected_path` when it differs).
    pub fn select_compare_left(&mut self) -> ChangeSet {
        let compare = self.presenter.compare_mut().select_left();
        self.refresh_metadata_read();
        ChangeSet {
            compare,
            ..ChangeSet::default()
        }
    }

    /// C# `Compare.SelectRight()` (`SelectedPath = RightPath`); see [`MainViewModel::select_compare_left`].
    pub fn select_compare_right(&mut self) -> ChangeSet {
        let compare = self.presenter.compare_mut().select_right();
        self.refresh_metadata_read();
        ChangeSet {
            compare,
            ..ChangeSet::default()
        }
    }

    /// Rust-only (C3): a zoom or pan of the Compare view. Changes only its shared view; the single view's zoom stays.
    /// Returns what [`crate::viewmodels::compare_view::apply_gesture`] returns; false without Compare.
    pub fn compare_gesture(&mut self, request: &crate::viewmodels::compare_view::CompareRequest) -> bool {
        self.compare_gesture_with_changes(request).0
    }

    /// [`Self::compare_gesture`] plus what the window has to apply: the gesture may have started a full-resolution load,
    /// swapped a cell between preview and original, or changed the "preview only" note of the status line (C4).
    pub fn compare_gesture_with_changes(
        &mut self,
        request: &crate::viewmodels::compare_view::CompareRequest,
    ) -> (bool, ChangeSet) {
        if !self.presenter.multi_view_visible() || self.presenter.survey().is_open() {
            return (false, ChangeSet::default());
        }
        let step = self.viewer.borrow().zoom_step();
        let result = self.presenter.compare_mut().apply_request(request, step);
        let changes = self.with_presenter(|presenter, env| presenter.refresh_multi_detail(env));
        (result, self.finish_presenter_call(changes))
    }

    /// Basic mode: the cells are at Fit again, as there is no zoom to take it back with.
    pub(super) fn reset_compare_view(&mut self) -> ChangeSet {
        if !self.presenter.multi_view_visible() {
            return ChangeSet::default();
        }
        *self.presenter.compare_mut().sync_view_mut() = crate::viewport::sync_view::SyncView::fit();
        let changes = self.with_presenter(|presenter, env| presenter.refresh_multi_detail(env));
        self.finish_presenter_call(changes)
    }

    /// Rust-only (C4): the Compare cells may have moved without a gesture (window size, DPI, status panel height). Loads or
    /// releases originals accordingly; nothing without Compare or when the geometry is the same.
    pub fn compare_layout_changed(
        &mut self,
        contents: [crate::input::primitives::RectD; 2],
        dpi_scale: f64,
    ) -> ChangeSet {
        if !self.presenter.multi_view_visible() || self.presenter.survey().is_open() {
            return ChangeSet::default();
        }
        let changes = self.with_presenter(|presenter, env| presenter.compare_layout_changed(env, contents, dpi_scale));
        self.finish_presenter_call(changes)
    }

    /// Test seam: the C# tests hold the `ReviewCatalog` object and move its current index behind the presenter's back
    /// (`_catalog.SetCurrent`, `_catalog.Reset`). The view model owns the catalog here, so those tests use this accessor.
    /// Never called by production code.
    #[doc(hidden)]
    pub fn catalog_mut_for_tests(&mut self) -> &mut pr_core::catalog::review_catalog::ReviewCatalog {
        &mut self.catalog
    }

    /// Test seam: the C# tests drive the compare view model directly (`vm.Compare.Select(path)`); here it lives inside the presenter.
    /// Never called by production code (the shell selects through the presenter's own commands).
    #[doc(hidden)]
    pub fn compare_mut_for_tests(&mut self) -> &mut crate::viewmodels::compare::CompareViewModel {
        self.presenter.compare_mut()
    }
}
