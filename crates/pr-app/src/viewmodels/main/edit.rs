//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E4; ADR-D-2026-12-22): edit mode without a panel.
//!
//! The mode follows the photo on screen. Its recipe is read on a worker when the mode reaches the photo; keys change
//! it, the presenter shows it, and it is saved [`EDIT_SAVE_DELAY`] after the last change, or at once when the photo,
//! the folder or the mode is left. Saves run one at a time. A deferred window close waits for them. A failed save is
//! kept and tried again at the next of these; one for a picture that is not there any more is dropped, and the session
//! reads the photo anew.

use std::cell::RefCell;
use std::sync::Arc;

use pr_core::abstractions::UiAction;
use pr_core::edit::recipe::EditRecipe;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::json_store::StoreError;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::eq_ignore_case;

use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::develop::{EditHandle, EditSource, is_photo_changed};
use crate::coordinators::zoom_detail::{IndicatorDelay, catch_job, default_indicator_delay};
use crate::input::review_command::{ReviewCommand, ReviewCommandType};
use crate::localization::feature_texts::{FeatureText, text_for};
use crate::viewmodels::edit::{EDIT_SAVE_DELAY, EditParam, PendingSave, SaveQueue, tone_of};

/// Thread names of the three jobs.
const OPEN_THREAD: &str = "PhotoReviewRs.EditOpen";
const DELAY_THREAD: &str = "PhotoReviewRs.EditDelay";
const SAVE_THREAD: &str = "PhotoReviewRs.EditSave";

/// What a worker of edit mode reports.
#[derive(Debug)]
pub enum EditEvent {
    /// The recipe of the photo was read for the session that asked with `id`.
    Opened {
        id: u64,
        result: Result<EditHandle, String>,
    },
    /// The save delay with this `id` elapsed.
    DelayElapsed { id: u64 },
    /// The running save ended.
    Saved { result: Result<(), StoreError> },
}

/// Edit mode on one photo.
struct Session {
    photo: String,
    param: EditParam,
    /// The id of the job that reads the recipe.
    open_id: u64,
    /// `None` while it is read: the keys that change values do nothing yet.
    handle: Option<EditHandle>,
    /// Changed and not queued for saving.
    dirty: bool,
    /// The read in flight must not replace the status line: it says why the photo is read again.
    keep_status: bool,
    /// The running save delay.
    timer: Option<(u64, CancelToken)>,
}

/// The state of edit mode in the view model.
pub(super) struct EditMode {
    pub(super) source: Option<Arc<dyn EditSource>>,
    delay: IndicatorDelay,
    session: Option<Session>,
    queue: SaveQueue,
    /// Saves that failed, to be tried again. Not waited for.
    failed: Vec<PendingSave>,
    next_id: u64,
    /// The status line edit mode wrote last; only that one is cleared again.
    shown_status: String,
    /// Window closes that wait for the saves.
    waiters: RefCell<Vec<UiAction>>,
}

impl Default for EditMode {
    fn default() -> Self {
        Self {
            source: None,
            delay: default_indicator_delay(),
            session: None,
            queue: SaveQueue::default(),
            failed: Vec::new(),
            next_id: 0,
            shown_status: String::new(),
            waiters: RefCell::new(Vec::new()),
        }
    }
}

impl EditMode {
    fn take_id(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        self.next_id
    }
}

impl Session {
    fn stop_timer(&mut self) {
        if let Some((_, cancel)) = self.timer.take() {
            cancel.cancel();
        }
    }
}

impl MainViewModel {
    /// Edit mode is open.
    pub fn is_edit_mode(&self) -> bool {
        self.edit.session.is_some()
    }

    /// The parameter the keys change; `None` outside edit mode.
    pub fn edit_param(&self) -> Option<EditParam> {
        self.edit.session.as_ref().map(|session| session.param)
    }

    /// The recipe being edited; `None` outside edit mode and while it is read.
    pub fn edit_recipe(&self) -> Option<EditRecipe> {
        self.edit
            .session
            .as_ref()
            .and_then(|session| session.handle)
            .map(|handle| handle.recipe)
    }

    /// Test seam: replaces the wait before a save.
    pub fn set_edit_delay(&mut self, delay: IndicatorDelay) {
        self.edit.delay = delay;
    }

    /// One command of the edit column of the key table.
    pub fn apply_edit_command(&mut self, command: ReviewCommand) -> ChangeSet {
        match command.kind {
            ReviewCommandType::ToggleEdit => self.toggle_edit_mode(),
            ReviewCommandType::EditSelect => self.edit_select(command.action_index),
            ReviewCommandType::EditAdjust => self.edit_adjust(command.action_index, command.force_picker),
            ReviewCommandType::EditReset => self.edit_reset(command.force_picker),
            _ => ChangeSet::default(),
        }
    }

    /// Closes edit mode, or opens it on the photo on screen. It does not open without edits connected, in Compare or
    /// the survey, or while keys that will change the photo still wait.
    pub fn toggle_edit_mode(&mut self) -> ChangeSet {
        if self.edit.session.is_some() {
            return self.leave_edit_mode();
        }
        if self.is_closed
            || self.edit.source.is_none()
            || !self.has_images()
            || self.multi_view_visible()
            || !self.deferred.is_empty()
        {
            return ChangeSet::default();
        }
        let Some(photo) = self.presenter.current_presented_path().map(str::to_owned) else {
            return ChangeSet::default();
        };
        self.open_edit_session(photo, EditParam::Exposure)
    }

    /// Chooses the parameter above (`delta` below zero) or below.
    pub fn edit_select(&mut self, delta: i32) -> ChangeSet {
        match self.edit.session.as_mut() {
            Some(session) if session.handle.is_some() => {
                session.param = session.param.neighbour(delta);
                self.show_edit_status()
            }
            _ => ChangeSet::default(),
        }
    }

    /// One step of the chosen parameter.
    pub fn edit_adjust(&mut self, delta: i32, large: bool) -> ChangeSet {
        self.change_edit(|param, recipe| param.stepped(recipe, delta, large))
    }

    /// Resets the chosen parameter, or all of them. The crop stays.
    pub fn edit_reset(&mut self, all: bool) -> ChangeSet {
        self.change_edit(|param, recipe| {
            if all {
                EditRecipe {
                    crop: recipe.crop,
                    ..EditRecipe::default()
                }
            } else {
                param.cleared(recipe)
            }
        })
    }

    /// Queues a changed recipe for saving now, and the ones whose save failed again.
    pub fn flush_edit(&mut self) {
        // Before the change of the session: a newer recipe of the same photo replaces the failed one.
        for save in std::mem::take(&mut self.edit.failed) {
            self.edit.queue.push(save);
        }
        if let Some(session) = self.edit.session.as_mut() {
            session.stop_timer();
            if let Some(handle) = session.handle
                && session.dirty
            {
                session.dirty = false;
                self.edit.queue.push(PendingSave {
                    photo: session.photo.clone(),
                    handle,
                });
            }
        }
        self.start_next_save();
    }

    fn change_edit(&mut self, change: impl FnOnce(EditParam, EditRecipe) -> EditRecipe) -> ChangeSet {
        if !self.deferred.is_empty() {
            return ChangeSet::default();
        }
        let Some(session) = self.edit.session.as_mut() else {
            return ChangeSet::default();
        };
        let param = session.param;
        let Some(handle) = session.handle.as_mut() else {
            return ChangeSet::default();
        };
        let recipe = change(param, handle.recipe);
        if recipe == handle.recipe {
            return self.show_edit_status();
        }
        handle.recipe = recipe;
        session.dirty = true;
        let photo = session.photo.clone();
        let changes = self.presenter.edit_preview(&photo, tone_of(&recipe));
        let mut result = self.finish_presenter_call(changes);
        self.restart_edit_timer();
        result.merge(self.show_edit_status());
        result
    }

    fn restart_edit_timer(&mut self) {
        let id = self.edit.take_id();
        let Some(session) = self.edit.session.as_mut() else {
            return;
        };
        session.stop_timer();
        let cancel = CancelToken::new();
        session.timer = Some((id, cancel.clone()));
        let delay = Arc::clone(&self.edit.delay);
        let inbox = self.inbox.clone();
        self.runner.run(
            DELAY_THREAD,
            Box::new(move || {
                if delay(EDIT_SAVE_DELAY, &cancel) {
                    inbox.send(MainEvent::Edit(EditEvent::DelayElapsed { id }));
                }
            }),
        );
    }

    /// Edit mode on `photo`: with the recipe still waiting to be saved when there is one, else read on a worker.
    fn open_edit_session(&mut self, photo: String, param: EditParam) -> ChangeSet {
        let open_id = self.edit.take_id();
        let handle = self.edit.queue.latest(&photo).or_else(|| {
            self.edit
                .failed
                .iter()
                .find(|save| eq_ignore_case(&save.photo, &photo))
                .map(|save| save.handle)
        });
        if handle.is_none() {
            self.read_edit(open_id, photo.clone());
        }
        self.edit.session = Some(Session {
            photo,
            param,
            open_id,
            handle,
            dirty: false,
            keep_status: false,
            timer: None,
        });
        if handle.is_some() {
            self.show_edit_status()
        } else {
            ChangeSet::default()
        }
    }

    fn read_edit(&self, id: u64, photo: String) {
        let Some(source) = self.edit.source.clone() else {
            return;
        };
        let inbox = self.inbox.clone();
        self.runner.run(
            OPEN_THREAD,
            Box::new(move || {
                let result = catch_job(|| source.open(&photo), Err);
                inbox.send(MainEvent::Edit(EditEvent::Opened { id, result }));
            }),
        );
    }

    fn start_next_save(&mut self) {
        let Some(source) = self.edit.source.clone() else {
            return;
        };
        let Some(save) = self.edit.queue.start() else {
            return;
        };
        let inbox = self.inbox.clone();
        self.runner.run(
            SAVE_THREAD,
            Box::new(move || {
                let result = catch_job(
                    || source.save(&save.photo, &save.handle),
                    |text| Err(StoreError::Io(std::io::Error::other(text))),
                );
                inbox.send(MainEvent::Edit(EditEvent::Saved { result }));
            }),
        );
    }

    fn show_edit_status(&mut self) -> ChangeSet {
        let Some(session) = self.edit.session.as_ref() else {
            return ChangeSet::default();
        };
        let Some(handle) = session.handle else {
            return ChangeSet::default();
        };
        let text = FeatureText::EditValue {
            param: session.param,
            value: session.param.value(&handle.recipe),
        };
        let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), text));
        self.edit.shown_status.clone_from(&text);
        self.set_status_text(&text)
    }

    fn clear_edit_status(&mut self) -> ChangeSet {
        let shown = std::mem::take(&mut self.edit.shown_status);
        if shown.is_empty() || self.event_status.text != shown {
            return ChangeSet::default();
        }
        self.set_status_text("")
    }

    /// Closes edit mode; a changed recipe is queued for saving.
    pub(super) fn leave_edit_mode(&mut self) -> ChangeSet {
        // Also without the mode: a failed save is tried again when the folder or the window is left.
        self.flush_edit();
        if self.edit.session.take().is_none() {
            return ChangeSet::default();
        }
        // The save delay may not have run: a full-resolution image on screen would keep showing the preview's edit.
        self.presenter.edit_settled();
        self.clear_edit_status()
    }

    /// Edit mode follows the photo on screen and closes when there is none or several.
    pub(super) fn sync_edit_mode(&mut self) -> ChangeSet {
        let Some(session) = self.edit.session.as_ref() else {
            return ChangeSet::default();
        };
        let shown = self
            .presenter
            .current_presented_path()
            .filter(|_| !self.presenter.multi_view_visible());
        let Some(shown) = shown else {
            return self.leave_edit_mode();
        };
        if eq_ignore_case(&session.photo, shown) {
            return ChangeSet::default();
        }
        let (photo, param) = (shown.to_owned(), session.param);
        let mut result = self.leave_edit_mode();
        result.merge(self.open_edit_session(photo, param));
        result
    }

    pub(super) fn handle_edit_event(&mut self, event: EditEvent) -> ChangeSet {
        match event {
            EditEvent::Opened { id, result } => self.on_edit_opened(id, result),
            EditEvent::DelayElapsed { id } => {
                let current = self
                    .edit
                    .session
                    .as_ref()
                    .and_then(|session| session.timer.as_ref())
                    .is_some_and(|(running, _)| *running == id);
                if current {
                    self.flush_edit();
                    self.presenter.edit_settled();
                }
                ChangeSet::default()
            }
            EditEvent::Saved { result } => self.on_edit_saved(result),
        }
    }

    fn on_edit_opened(&mut self, id: u64, result: Result<EditHandle, String>) -> ChangeSet {
        let Some(session) = self.edit.session.as_mut() else {
            return ChangeSet::default();
        };
        if session.open_id != id || session.handle.is_some() {
            return ChangeSet::default();
        }
        match result {
            Ok(handle) => {
                session.handle = Some(handle);
                let keep_status = std::mem::take(&mut session.keep_status);
                let photo = session.photo.clone();
                // The recipe may be newer than what is shown (saved by another window, or for a copy of the picture).
                let changes = self.presenter.edit_opened(&photo, tone_of(&handle.recipe));
                let mut result = self.finish_presenter_call(changes);
                if !keep_status {
                    result.merge(self.show_edit_status());
                }
                result
            }
            Err(detail) => {
                let photo = session.photo.clone();
                self.edit.session = None;
                let file = get_file_name(&photo);
                let text = self
                    .with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::EditUnavailable { file, detail: &detail }));
                self.log.error(&text, None);
                self.set_failure_status(&text)
            }
        }
    }

    fn on_edit_saved(&mut self, result: Result<(), StoreError>) -> ChangeSet {
        let Some(done) = self.edit.queue.finish() else {
            return ChangeSet::default();
        };
        let changed = matches!(&result, Err(error) if is_photo_changed(error));
        if changed {
            self.reread_edit(&done.photo);
        }
        let newer = self.edit.queue.has(&done.photo)
            || self
                .edit
                .session
                .as_ref()
                .is_some_and(|session| session.dirty && eq_ignore_case(&session.photo, &done.photo));
        // Kept to be tried again, and still shown. Not for another picture, and not while a window close waits: that
        // one reports it and goes on.
        if !newer && result.is_err() && !changed && !self.close_deferred.get() {
            self.edit.failed.push(done.clone());
        } else if !newer {
            self.presenter.edit_saved(&done.photo, result.is_ok());
        }
        let mut changes = ChangeSet::default();
        if let Err(error) = result {
            let file = get_file_name(&done.photo);
            let detail = error.to_string();
            let text =
                self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::EditNotSaved { file, detail: &detail }));
            self.log.error(&text, None);
            changes.merge(self.set_failure_status(&text));
            if self.close_deferred.get() {
                self.close_failures.push(text);
            }
        }
        self.start_next_save();
        // Before anything can release a gate: a waiting close must not run under the dialog.
        self.show_close_failures();
        self.release_idle_waiters();
        changes
    }

    /// Another picture is at `photo`: a session on it forgets its values and reads them anew.
    fn reread_edit(&mut self, photo: &str) {
        let id = self.edit.take_id();
        let Some(session) = self.edit.session.as_mut() else {
            return;
        };
        if !eq_ignore_case(&session.photo, photo) {
            return;
        }
        session.stop_timer();
        session.dirty = false;
        session.handle = None;
        session.keep_status = true;
        session.open_id = id;
        self.read_edit(id, photo.to_owned());
    }

    /// The session and the waiting saves follow renamed files.
    pub(super) fn retarget_edit(&mut self, renames: &PathKeyMap) {
        self.edit.queue.rename(renames);
        for save in &mut self.edit.failed {
            if let Some(renamed) = renames.get(&save.photo) {
                save.photo.clone_from(renamed);
            }
        }
        let mut reread = None;
        if let Some(session) = self.edit.session.as_mut()
            && let Some(renamed) = renames.get(&session.photo)
        {
            session.photo.clone_from(renamed);
            // The read in flight names the old file.
            if session.handle.is_none() {
                reread = Some(renamed.clone());
            }
        }
        if let Some(photo) = reread {
            let id = self.edit.take_id();
            if let Some(session) = self.edit.session.as_mut() {
                session.open_id = id;
            }
            self.read_edit(id, photo);
        }
    }

    /// The newest recipe of `photo` that may not be in the store yet.
    pub(super) fn unsaved_edit(&self, photo: &str) -> Option<EditRecipe> {
        let session = self
            .edit
            .session
            .as_ref()
            .filter(|session| session.dirty && eq_ignore_case(&session.photo, photo))
            .and_then(|session| session.handle);
        let failed = || {
            let save = self
                .edit
                .failed
                .iter()
                .rev()
                .find(|save| eq_ignore_case(&save.photo, photo));
            save.map(|save| save.handle)
        };
        session
            .or_else(|| self.edit.queue.latest(photo))
            .or_else(failed)
            .map(|handle| handle.recipe)
    }

    /// A save failed and was not tried again yet.
    pub(super) fn edit_retry_waiting(&self) -> bool {
        !self.edit.failed.is_empty()
    }

    /// A change is not in the store yet.
    pub(super) fn edit_outstanding(&self) -> bool {
        !self.edit.queue.is_empty() || self.edit.session.as_ref().is_some_and(|session| session.dirty)
    }

    /// A change is not stored or a recipe is being read.
    pub(super) fn edit_busy(&self) -> bool {
        self.edit_outstanding()
            || self
                .edit
                .session
                .as_ref()
                .is_some_and(|session| session.handle.is_none())
    }

    pub(super) fn add_edit_waiter(&self, waiter: UiAction) {
        self.edit.waiters.borrow_mut().push(waiter);
    }

    pub(super) fn take_edit_waiters(&self) -> Vec<UiAction> {
        std::mem::take(&mut *self.edit.waiters.borrow_mut())
    }
}
