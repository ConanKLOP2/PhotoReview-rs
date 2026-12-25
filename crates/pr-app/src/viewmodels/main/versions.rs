//! Rust-only, no C# counterpart: the stored versions of the edits of the photo in edit mode
//! (`pr_core::edit::versions`). The photo keeps one current edit; applying a version makes it that edit, as one history
//! step, so Ctrl+Z gives the replaced one back. A neutral current edit is replaced at once; any other is first kept as a
//! version of its own unless the store holds it already, and when that fails the user is asked. The store decides, not
//! the list of this window: another window may have changed it.
//!
//! Every read and write of the store runs on a worker, one at a time. A list waits for a pending save of its photo. A
//! window close waits for a write. A photo file is never touched.

use std::collections::VecDeque;
use std::sync::Arc;

use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::{EditStore, Fingerprint};
use pr_core::edit::versions::{Version, VersionError};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::json_store::StoreError;
use pr_core::text::eq_ignore_case;

use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::workspace_texts::{self, WorkspaceText, text_for};

const VERSIONS_THREAD: &str = "PhotoReviewRs.Versions";

/// What a click in the versions panel asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionCommand {
    /// Keeps the current edit as a new version.
    Save,
    Apply(u64),
    /// Writes the current edit over a version.
    Replace(u64),
    Rename(u64),
    Delete(u64),
    /// Brings the version deleted last back.
    UndoDelete,
}

/// What the versions panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionsView {
    pub photo: String,
    pub folder_epoch: i64,
    /// Empty also while they are read.
    pub versions: Vec<Version>,
    /// The store could not be read.
    pub unreadable: bool,
    /// The name of the version [`VersionCommand::UndoDelete`] brings back.
    pub restorable: Option<String>,
}

/// What the worker of the versions reports.
#[derive(Debug)]
pub struct VersionsEvent {
    written: Result<(), VersionError>,
    /// The versions after it.
    list: Result<Vec<Version>, VersionError>,
}

/// The picture the versions belong to.
#[derive(Debug, Clone)]
struct Subject {
    photo: String,
    of: Fingerprint,
}

impl Subject {
    fn is(&self, photo: &str, of: Fingerprint) -> bool {
        self.of == of && eq_ignore_case(&self.photo, photo)
    }
}

#[derive(Debug, Clone)]
enum VersionOp {
    List,
    Add {
        name: String,
        recipe: EditRecipe,
    },
    /// Keeps `current` as a version, then makes `apply` the edit of the photo.
    Keep {
        name: String,
        current: EditRecipe,
        apply: Box<EditRecipe>,
        folder_epoch: i64,
    },
    Replace {
        id: u64,
        recipe: EditRecipe,
    },
    Rename {
        id: u64,
        name: String,
    },
    Remove {
        id: u64,
        name: String,
    },
    Restore {
        id: u64,
    },
}

fn write(store: &EditStore, photo: &str, of: Fingerprint, op: &VersionOp) -> Result<(), VersionError> {
    match op {
        VersionOp::List => Ok(()),
        VersionOp::Add { name, recipe } => store.add_version(photo, of, name, recipe).map(|_| ()),
        VersionOp::Keep { name, current, .. } => {
            // A version holds no masks: they stay with the photo.
            let wanted = current.clamped().without_locals();
            let versions = store.versions(photo, of)?;
            if versions.iter().any(|kept| kept.readable && kept.recipe == wanted) {
                return Ok(());
            }
            store.add_version(photo, of, name, current).map(|_| ())
        }
        VersionOp::Replace { id, recipe } => store.replace_version(photo, of, *id, recipe),
        VersionOp::Rename { id, name } => store.rename_version(photo, of, *id, name),
        VersionOp::Remove { id, .. } => store.set_version_removed(photo, of, *id, true),
        VersionOp::Restore { id } => store.set_version_removed(photo, of, *id, false),
    }
}

#[derive(Debug)]
struct VersionJob {
    subject: Subject,
    op: VersionOp,
}

/// The versions of one window.
#[derive(Default)]
pub(super) struct VersionsState {
    store: Option<Arc<EditStore>>,
    /// The list read last; `None` inside: it could not be read.
    listed: Option<(Subject, Option<Vec<Version>>)>,
    queue: VecDeque<VersionJob>,
    running: Option<VersionJob>,
    /// The versions deleted in this window, the latest last, with their names.
    deleted: Vec<(Subject, u64, String)>,
}

impl MainViewModel {
    /// Connects the versions of `edits.json`: the panel, the files that move and the duplicate cleanup. Nothing is read
    /// until the panel is shown.
    pub fn set_version_store(&mut self, store: Arc<EditStore>) {
        self.file_action_controller.set_version_store(Arc::clone(&store));
        self.duplicate_controller.set_version_store(Arc::clone(&store));
        self.versions.store = Some(store);
    }

    pub(super) fn version_store(&self) -> Option<Arc<EditStore>> {
        self.versions.store.clone()
    }

    /// What the versions panel shows; `None` without a store, outside edit mode and while the recipe is read.
    pub fn versions_view(&self) -> Option<VersionsView> {
        self.versions.store.as_ref()?;
        let (photo, of, _) = self.version_subject()?;
        let listed = self
            .versions
            .listed
            .as_ref()
            .filter(|(subject, _)| subject.is(&photo, of));
        Some(VersionsView {
            folder_epoch: self.folder_load_epoch,
            versions: listed.and_then(|(_, list)| list.clone()).unwrap_or_default(),
            unreadable: listed.is_some_and(|(_, list)| list.is_none()),
            restorable: self.last_deleted(&photo, of).map(|(_, name)| name),
            photo,
        })
    }

    /// Reads the versions of the photo in edit mode, once, while their panel is shown (`visible`).
    pub fn want_versions(&mut self, visible: bool) -> ChangeSet {
        let subject = visible.then(|| self.version_subject()).flatten();
        let Some((photo, of, _)) = subject.filter(|_| self.versions.store.is_some()) else {
            // Read again when shown again: another window may have changed them.
            self.versions.listed = None;
            return ChangeSet::default();
        };
        let listed = self
            .versions
            .listed
            .as_ref()
            .is_some_and(|(subject, _)| subject.is(&photo, of));
        let asked = self
            .versions
            .running
            .iter()
            .chain(&self.versions.queue)
            .any(|job| job.subject.is(&photo, of));
        if !listed && !asked {
            // The list of a photo passed by is not wanted any more.
            self.versions.queue.retain(|job| !matches!(job.op, VersionOp::List));
            self.queue_version_job(Subject { photo, of }, VersionOp::List);
        }
        ChangeSet::default()
    }

    /// One command of the versions panel, for the `photo` and folder load it was built from.
    pub fn apply_version_command(&mut self, photo: &str, folder_epoch: i64, command: VersionCommand) -> ChangeSet {
        if self.is_closed
            || folder_epoch != self.folder_load_epoch
            || !self.deferred.is_empty()
            || self.multi_view_visible()
            || self.versions.store.is_none()
        {
            return ChangeSet::default();
        }
        // A file that moves takes its versions along: nothing is written beside it.
        if self.file_action_gate.is_held() || self.batch_edit_running() {
            return self.show_operation_busy();
        }
        let Some((shown, of, current)) = self
            .version_subject()
            .filter(|(shown, ..)| eq_ignore_case(shown, photo))
        else {
            return ChangeSet::default();
        };
        // One change at a time: a second click waits for the list the first one brings.
        if self.versions_writing() {
            return ChangeSet::default();
        }
        let read = self
            .versions
            .listed
            .as_ref()
            .filter(|(subject, _)| subject.is(&shown, of))
            .map(|(_, list)| list.clone());
        // The number in a new name comes from the list: not before it has arrived.
        if command == VersionCommand::Save && read.is_none() {
            return ChangeSet::default();
        }
        let list = read.flatten().unwrap_or_default();
        let code = self.with_ctx(|ctx| ctx.texts.code().to_owned());
        let subject = Subject { photo: shown, of };
        let find = |id: u64| list.iter().find(|version| version.id == id);
        match command {
            VersionCommand::Save => {
                let highest = list.iter().map(|version| version.id).max();
                // The first id is 2: the current edit counts as version 1.
                let number = highest.map_or(2, |id| id.saturating_add(1));
                let name = workspace_texts::version_name(&code, number);
                self.queue_version_job(subject, VersionOp::Add { name, recipe: current });
            }
            VersionCommand::Apply(id) => {
                let Some(version) = find(id).filter(|version| version.readable) else {
                    return ChangeSet::default();
                };
                let apply = version.recipe.clone();
                if current.without_locals().is_neutral() {
                    return self.apply_stored_recipe(apply);
                }
                let name = workspace_texts::before_applying(&code, &version.name);
                self.queue_version_job(
                    subject,
                    VersionOp::Keep {
                        name,
                        current,
                        apply: Box::new(apply),
                        folder_epoch,
                    },
                );
            }
            VersionCommand::Replace(id) => {
                let Some(version) = find(id).filter(|version| version.readable) else {
                    return ChangeSet::default();
                };
                let question = workspace_texts::replace_version_question(&code, &version.name);
                let title = text_for(&code, WorkspaceText::ReplaceVersion);
                if self.dialog_service.show_confirmation(&title, &question) {
                    self.queue_version_job(subject, VersionOp::Replace { id, recipe: current });
                }
            }
            VersionCommand::Rename(id) => {
                let Some(version) = find(id) else {
                    return ChangeSet::default();
                };
                let title = text_for(&code, WorkspaceText::RenameVersion);
                let label = text_for(&code, WorkspaceText::VersionName);
                let typed = self.dialog_service.prompt_text(&title, &label, &version.name);
                if let Some(name) = typed
                    .map(|typed| typed.trim().to_owned())
                    .filter(|name| !name.is_empty())
                {
                    self.queue_version_job(subject, VersionOp::Rename { id, name });
                }
            }
            VersionCommand::Delete(id) => {
                let Some(version) = find(id) else {
                    return ChangeSet::default();
                };
                let name = version.name.clone();
                self.queue_version_job(subject, VersionOp::Remove { id, name });
            }
            VersionCommand::UndoDelete => {
                if let Some((id, _)) = self.last_deleted(&subject.photo, of) {
                    self.queue_version_job(subject, VersionOp::Restore { id });
                }
            }
        }
        ChangeSet::default()
    }

    fn last_deleted(&self, photo: &str, of: Fingerprint) -> Option<(u64, String)> {
        self.versions
            .deleted
            .iter()
            .rev()
            .find(|(subject, ..)| subject.is(photo, of))
            .map(|(_, id, name)| (*id, name.clone()))
    }

    fn queue_version_job(&mut self, subject: Subject, op: VersionOp) {
        self.versions.queue.push_back(VersionJob { subject, op });
        self.start_version_job();
    }

    pub(super) fn start_version_job(&mut self) {
        if self.versions.running.is_some() {
            return;
        }
        let Some(store) = self.versions.store.clone() else {
            return;
        };
        // The list waits for the save of its photo.
        let waits = self
            .versions
            .queue
            .front()
            .is_some_and(|job| matches!(job.op, VersionOp::List) && self.edit_save_pending(&job.subject.photo));
        if waits {
            return;
        }
        let Some(job) = self.versions.queue.pop_front() else {
            return;
        };
        let (subject, op) = (job.subject.clone(), job.op.clone());
        self.versions.running = Some(job);
        let inbox = self.inbox.clone();
        self.runner.run(
            VERSIONS_THREAD,
            Box::new(move || {
                let (written, list) = catch_job(
                    || {
                        let written = write(&store, &subject.photo, subject.of, &op);
                        (written, store.versions(&subject.photo, subject.of))
                    },
                    |text| {
                        let error = || VersionError::Store(StoreError::Io(std::io::Error::other(text.clone())));
                        (Err(error()), Err(error()))
                    },
                );
                inbox.send(MainEvent::Versions(VersionsEvent { written, list }));
            }),
        );
    }

    pub(super) fn handle_versions_event(&mut self, event: VersionsEvent) -> ChangeSet {
        let Some(VersionJob { subject, op }) = self.versions.running.take() else {
            return ChangeSet::default();
        };
        let list = match event.list {
            Ok(list) => Some(list),
            Err(error) => {
                self.log.error(&format!("Versions could not be read: {error}"), None);
                None
            }
        };
        self.versions.listed = Some((subject.clone(), list));
        let mut changes = ChangeSet {
            workspace: self.workspace_layout_on(),
            ..ChangeSet::default()
        };
        match (op, event.written) {
            (VersionOp::List, _) => {}
            (
                VersionOp::Keep {
                    current,
                    apply,
                    folder_epoch,
                    ..
                },
                written,
            ) => {
                changes.merge(match written {
                    Ok(()) => self.apply_version(&subject, folder_epoch, &current, *apply),
                    Err(error) => self.ask_to_apply(&subject, folder_epoch, &current, *apply, &error),
                });
            }
            (VersionOp::Remove { id, name }, Ok(())) => self.versions.deleted.push((subject, id, name)),
            (VersionOp::Restore { id }, Ok(())) => self
                .versions
                .deleted
                .retain(|(deleted, other, _)| !(*other == id && deleted.is(&subject.photo, subject.of))),
            (_, Ok(())) => {}
            (_, Err(error)) => changes.merge(self.version_not_saved(&error)),
        }
        self.start_version_job();
        // Before anything can release a gate: a waiting close must not run under the dialog.
        self.show_close_failures();
        self.release_idle_waiters();
        changes
    }

    /// The photo, the folder and the edit are still those a version was chosen for.
    fn still_applies(&self, subject: &Subject, folder_epoch: i64, current: &EditRecipe) -> bool {
        !self.is_closed
            && !self.close_deferred.get()
            && folder_epoch == self.folder_load_epoch
            && self
                .version_subject()
                .is_some_and(|(photo, of, recipe)| subject.is(&photo, of) && recipe == *current)
    }

    fn apply_version(
        &mut self,
        subject: &Subject,
        folder_epoch: i64,
        current: &EditRecipe,
        recipe: EditRecipe,
    ) -> ChangeSet {
        if !self.still_applies(subject, folder_epoch, current) {
            return ChangeSet::default();
        }
        self.apply_stored_recipe(recipe)
    }

    /// The current edit could not be kept: it is replaced only when the user says so.
    fn ask_to_apply(
        &mut self,
        subject: &Subject,
        folder_epoch: i64,
        current: &EditRecipe,
        recipe: EditRecipe,
        error: &VersionError,
    ) -> ChangeSet {
        if !self.still_applies(subject, folder_epoch, current) {
            return self.version_not_saved(error);
        }
        self.log
            .error(&format!("The edit was not kept as a version: {error}"), None);
        let detail = self.version_error_text(error);
        let (title, question) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            (
                text_for(code, WorkspaceText::PanelVersions),
                workspace_texts::apply_without_keeping(code, &detail),
            )
        });
        if !self.dialog_service.show_confirmation(&title, &question) {
            return ChangeSet::default();
        }
        self.apply_version(subject, folder_epoch, current, recipe)
    }

    fn version_error_text(&self, error: &VersionError) -> String {
        let text = match error {
            VersionError::TooMany => WorkspaceText::TooManyVersions,
            VersionError::Full => WorkspaceText::NoRoomForVersions,
            VersionError::Missing => WorkspaceText::VersionGone,
            VersionError::Store(error) => return error.to_string(),
        };
        self.with_ctx(|ctx| text_for(ctx.texts.code(), text))
    }

    fn version_not_saved(&mut self, error: &VersionError) -> ChangeSet {
        let detail = self.version_error_text(error);
        let text = self.with_ctx(|ctx| workspace_texts::version_not_saved(ctx.texts.code(), &detail));
        self.report_version_failure(text)
    }

    fn report_version_failure(&mut self, text: String) -> ChangeSet {
        self.log.error(&text, None);
        if self.close_deferred.get() {
            self.close_failures.push(text.clone());
        }
        self.set_failure_status(&text)
    }

    /// The versions a file action could not take along, told once the action is over.
    pub(super) fn report_version_failures(&mut self) -> ChangeSet {
        let mut result = ChangeSet::default();
        if self.active_gate_turn.is_some() {
            return result;
        }
        let failures = self.file_action_controller.take_version_failures();
        if failures.is_empty() {
            return result;
        }
        for detail in failures {
            let text = self.with_ctx(|ctx| workspace_texts::versions_not_followed(ctx.texts.code(), &detail));
            result.merge(self.report_version_failure(text));
        }
        self.show_close_failures();
        result
    }

    /// A change of the versions waits or runs.
    pub(super) fn versions_writing(&self) -> bool {
        self.versions
            .running
            .iter()
            .chain(&self.versions.queue)
            .any(|job| !matches!(job.op, VersionOp::List))
    }

    /// A read or a change of the versions waits or runs.
    pub(super) fn versions_busy(&self) -> bool {
        self.versions.running.is_some() || !self.versions.queue.is_empty()
    }

    /// Renamed files take what this window holds about their versions along; the store follows in the file job.
    pub(super) fn retarget_versions(&mut self, renames: &PathKeyMap) {
        let state = &mut self.versions;
        let subjects = state
            .listed
            .iter_mut()
            .map(|(subject, _)| subject)
            .chain(state.queue.iter_mut().map(|job| &mut job.subject))
            .chain(state.deleted.iter_mut().map(|(subject, ..)| subject));
        for subject in subjects {
            if let Some(renamed) = renames.get(&subject.photo) {
                subject.photo.clone_from(renamed);
            }
        }
    }
}
