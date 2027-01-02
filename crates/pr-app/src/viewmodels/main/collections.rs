//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, L8): the collections and the Quick Collection of the view
//! model. The store is `pr_core::library::collections`; nothing here touches it on the UI thread.
//!
//! - One job at a time, in the order of the keys, and none starts while the file-action gate is held. A file action or
//!   Undo that gets the gate while a toggle is running waits for it, so a toggle never races the action that moves its
//!   photo. A waiting toggle follows a move, a rename and their undo.
//! - A change of the selected photos (`batch_collection`) is one job of the same queue.
//! - A toggle makes no collection but the Quick Collection: one that another window deleted or renamed stays gone.
//! - The list on screen is the one the last job read. It is read again when a folder opens and after a file action.
//! - Every failed write, the follow of a file action included, is shown to the user; a failed read is only logged.
//! - A window close waits until nothing is left to write.

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use pr_core::abstractions::UiAction;
use pr_core::catalog::types::CatalogEntry;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::collections::{Collection, CollectionStore, QUICK_COLLECTION};
use pr_core::library::json_store::StoreError;
use pr_core::library::query::CollectionIndex;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::{eq_ignore_case, ignore_case_key};

use super::batch_collection::{CollectionBatch, CollectionUndo};
use super::list_view::ListOf;
use super::navigation::Deferred;
use super::rating::AfterWrites;
use super::selection::PhotoCommand;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::feature_texts::{self, FeatureText, text_for};
use crate::menus::collections::{CollectionAction, CollectionItem, CollectionList, CollectionMenuState, display_name};

/// Longest name a collection gets from the name box.
const MAX_NAME_CHARS: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CollectionOp {
    /// Read the list again.
    Load,
    Toggle {
        name: String,
        paths: Vec<String>,
        /// The photo of the key, for the status line.
        photo: String,
    },
    /// The selected photos go in; a member stays one.
    Add(CollectionBatch),
    /// The Undo of an `Add`: what it added goes out.
    Remove(CollectionBatch),
    Create {
        name: String,
    },
    Rename {
        from: String,
        to: String,
    },
    Delete {
        name: String,
    },
}

/// What a finished job did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollectionDone {
    Nothing,
    Added,
    Removed,
    /// An add of several photos: the files that were not members yet.
    AddedNew(Vec<String>),
    NameTaken,
    /// The collection of a toggle is not in the file any more.
    Gone,
}

/// Rust-only (L8): what the collection jobs report.
#[derive(Debug)]
pub enum CollectionsEvent {
    /// The running job is over. `list` is the file as it is now, when it could be read.
    Done {
        outcome: Result<CollectionDone, String>,
        list: Option<Vec<Collection>>,
    },
    /// The file-action gate became free.
    GateFree,
}

/// The collections of one window.
#[derive(Default)]
pub(super) struct CollectionsState {
    store: Option<Arc<CollectionStore>>,
    /// Each collection with the keys of its members.
    list: Vec<(Collection, HashSet<String>)>,
    /// `list` was read at least once.
    loaded: bool,
    queue: VecDeque<CollectionOp>,
    running: Option<CollectionOp>,
    waiting_gate: bool,
    /// Window-close waiters kept until the writes are done.
    idle_waiters: RefCell<Vec<UiAction>>,
    pub(super) undo: CollectionUndo,
}

impl CollectionsState {
    pub(super) fn connect(&mut self, store: Arc<CollectionStore>) {
        self.store = Some(store);
    }

    pub(super) fn store(&self) -> Option<Arc<CollectionStore>> {
        self.store.clone()
    }

    pub(super) fn idle(&self) -> bool {
        self.running.is_none() && self.queue.is_empty()
    }

    /// A change of members is on its worker: a file action must not move its photos until it is over.
    pub(super) fn toggle_running(&self) -> bool {
        matches!(
            self.running,
            Some(CollectionOp::Toggle { .. } | CollectionOp::Add(_) | CollectionOp::Remove(_))
        )
    }

    /// An add of several photos, or its Undo, is running or queued: what Ctrl+Z would take is not settled yet.
    pub(super) fn batch_outstanding(&self) -> bool {
        self.running
            .iter()
            .chain(&self.queue)
            .any(|op| matches!(op, CollectionOp::Add(_) | CollectionOp::Remove(_)))
    }

    /// A change is running or queued.
    fn writing(&self) -> bool {
        self.running
            .iter()
            .chain(&self.queue)
            .any(|op| *op != CollectionOp::Load)
    }

    /// Whether there is a collection `name`; `None` until the list was read.
    pub(super) fn known(&self, name: &str) -> Option<bool> {
        self.loaded.then(|| self.members(name).is_some())
    }

    /// The members for a saved filter; `None` until the list was read.
    pub(super) fn index(&self) -> Option<CollectionIndex> {
        self.loaded.then(|| {
            let list: Vec<Collection> = self.list.iter().map(|(collection, _)| collection.clone()).collect();
            CollectionIndex::new(&list)
        })
    }

    /// The files of the collection `name`, as stored.
    pub(super) fn paths_of(&self, name: &str) -> Option<Arc<[String]>> {
        self.list.iter().find_map(|(collection, _)| {
            eq_ignore_case(&collection.name, name).then(|| collection.members.clone().into())
        })
    }

    pub(super) fn members(&self, name: &str) -> Option<&HashSet<String>> {
        self.list
            .iter()
            .find_map(|(collection, keys)| eq_ignore_case(&collection.name, name).then_some(keys))
    }

    fn any_member(&self) -> bool {
        self.list.iter().any(|(_, keys)| !keys.is_empty())
    }

    /// One of the image files of `entry` is in the collection `name`.
    pub(super) fn holds(&self, name: &str, entry: &CatalogEntry) -> bool {
        self.members(name)
            .is_some_and(|keys| entry_keys(entry).iter().any(|key| keys.contains(key)))
    }

    /// Files were moved or renamed: the changes that still wait, and the Undo on offer, follow them.
    pub(super) fn retarget(&mut self, moves: &PathKeyMap) {
        let follow = |path: &mut String| {
            if let Some(new) = moves.get(path) {
                path.clone_from(new);
            }
        };
        for op in &mut self.queue {
            match op {
                CollectionOp::Toggle { paths, photo, .. } => {
                    paths.iter_mut().chain(std::iter::once(photo)).for_each(follow);
                }
                CollectionOp::Add(batch) | CollectionOp::Remove(batch) => {
                    batch.photos.iter_mut().flatten().for_each(follow);
                }
                CollectionOp::Load
                | CollectionOp::Create { .. }
                | CollectionOp::Rename { .. }
                | CollectionOp::Delete { .. } => {}
            }
        }
        self.undo.retarget(moves);
    }

    fn replace(&mut self, list: Vec<Collection>) {
        self.loaded = true;
        self.list = list
            .into_iter()
            .map(|collection| {
                let keys = collection
                    .members
                    .iter()
                    .map(|member| ignore_case_key(member))
                    .collect();
                (collection, keys)
            })
            .collect();
    }
}

pub(super) fn entry_keys(entry: &CatalogEntry) -> Vec<String> {
    match entry.capture_group.as_ref() {
        Some(group) => group.image_paths().iter().map(|path| ignore_case_key(path)).collect(),
        None => vec![ignore_case_key(entry.path())],
    }
}

/// The job: the change, then the list as the file has it.
fn run(store: &CollectionStore, op: &CollectionOp) -> (Result<CollectionDone, String>, Option<Vec<Collection>>) {
    let outcome: Result<CollectionDone, StoreError> = match op {
        CollectionOp::Load => Ok(CollectionDone::Nothing),
        CollectionOp::Toggle { name, paths, .. } => store.toggle(name, paths).map(|added| match added {
            Some(true) => CollectionDone::Added,
            Some(false) => CollectionDone::Removed,
            None => CollectionDone::Gone,
        }),
        CollectionOp::Add(batch) => store.add_new(&batch.name, &batch.files()).map(|added| match added {
            Some(new) => CollectionDone::AddedNew(new),
            None => CollectionDone::Gone,
        }),
        CollectionOp::Remove(batch) => store.remove(&batch.name, &batch.files()).and_then(|()| {
            let there = store
                .load()?
                .iter()
                .any(|other| eq_ignore_case(&other.name, &batch.name));
            Ok(if there {
                CollectionDone::Nothing
            } else {
                CollectionDone::Gone
            })
        }),
        CollectionOp::Create { name } => store.create(name).map(|created| {
            if created {
                CollectionDone::Nothing
            } else {
                CollectionDone::NameTaken
            }
        }),
        CollectionOp::Rename { from, to } => store.rename(from, to).and_then(|renamed| {
            if renamed {
                return Ok(CollectionDone::Nothing);
            }
            let list = store.load()?;
            let exists = |name: &str| list.iter().any(|other| eq_ignore_case(&other.name, name));
            Ok(if !exists(from) {
                CollectionDone::Gone
            } else if exists(to) {
                CollectionDone::NameTaken
            } else {
                CollectionDone::Nothing
            })
        }),
        CollectionOp::Delete { name } => store.delete(name).map(|_| CollectionDone::Nothing),
    };
    match store.load() {
        Err(error) if *op == CollectionOp::Load => (Err(error.to_string()), None),
        list => (outcome.map_err(|error| error.to_string()), list.ok()),
    }
}

/// The name box text as a name: no control characters, trimmed, at most [`MAX_NAME_CHARS`]; `None` when empty.
fn clean_name(typed: &str) -> Option<String> {
    let visible: String = typed.chars().filter(|c| !c.is_control()).collect();
    let short: String = visible.trim().chars().take(MAX_NAME_CHARS).collect();
    let name = short.trim_end();
    (!name.is_empty()).then(|| name.to_owned())
}

/// The Quick Collection under any of its names: it cannot be made, renamed or deleted.
pub(super) fn is_quick_name(name: &str) -> bool {
    [
        QUICK_COLLECTION.to_owned(),
        feature_texts::english(FeatureText::QuickCollection),
        feature_texts::vietnamese(FeatureText::QuickCollection),
    ]
    .iter()
    .any(|quick| eq_ignore_case(quick, name))
}

impl MainViewModel {
    /// True when the `B` key and the collections menu are on.
    pub fn collections_enabled(&self) -> bool {
        self.collections.store.is_some() && !self.basic_mode()
    }

    /// The `B` key: the photo on screen goes into the Quick Collection, or out of it. It waits behind the keys that
    /// wait for the Explorer order.
    pub fn toggle_quick_collection(&mut self) -> ChangeSet {
        if !self.collections_enabled() || self.park_if_order_pending(Deferred::ToggleQuickCollection) {
            return ChangeSet::default();
        }
        self.toggle_in_collection(QUICK_COLLECTION)
    }

    /// Queues the toggle of the photo on screen (the selected cell of Compare), fixed now.
    pub(super) fn toggle_in_collection(&mut self, name: &str) -> ChangeSet {
        if let Some(refused) = self.route_photo_command(PhotoCommand::Collection { name: name.to_owned() }) {
            return refused;
        }
        if let Some(photo) = self.action_source() {
            self.drop_batch_undos();
            let paths = self.photo_paths(&photo);
            self.queue_collection_op(CollectionOp::Toggle {
                name: name.to_owned(),
                paths,
                photo,
            });
        }
        ChangeSet::default()
    }

    /// The image files that are `photo`: both of a capture pair.
    fn photo_paths(&self, photo: &str) -> Vec<String> {
        self.catalog
            .find(photo)
            .or_else(|| self.catalog.current())
            .and_then(|entry| entry.capture_group.as_ref())
            .filter(|group| group.image_paths().iter().any(|path| eq_ignore_case(path, photo)))
            .map_or_else(|| vec![photo.to_owned()], |group| group.image_paths().to_vec())
    }

    /// The Quick Collection holds the photo at `path` (a capture pair by either file); for the cell badges.
    pub(super) fn quick_holds(&self, path: &str) -> bool {
        self.catalog
            .find(path)
            .is_some_and(|entry| self.collections.holds(QUICK_COLLECTION, entry))
    }

    /// For the badge.
    pub(super) fn in_quick_collection(&self) -> bool {
        let Some(keys) = self
            .collections
            .members(QUICK_COLLECTION)
            .filter(|keys| !keys.is_empty())
        else {
            return false;
        };
        self.action_source().is_some_and(|photo| {
            self.photo_paths(&photo)
                .iter()
                .any(|path| keys.contains(&ignore_case_key(path)))
        })
    }

    pub(super) fn queue_collection_op(&mut self, op: CollectionOp) {
        if self.collections.store.is_none() {
            return;
        }
        if op == CollectionOp::Load && self.collections.queue.back() == Some(&CollectionOp::Load) {
            return;
        }
        self.collections.queue.push_back(op);
        self.start_collection_job();
    }

    fn start_collection_job(&mut self) {
        if self.collections.running.is_some() || self.collections.queue.is_empty() {
            return;
        }
        let Some(store) = self.collections.store.clone() else {
            return;
        };
        if self.file_action_gate.is_held() {
            if !self.collections.waiting_gate {
                self.collections.waiting_gate = true;
                let inbox = self.inbox.clone();
                self.file_action_gate.when_released(Box::new(move || {
                    inbox.send(MainEvent::Collections(CollectionsEvent::GateFree));
                }));
            }
            return;
        }
        let Some(op) = self.collections.queue.pop_front() else {
            return;
        };
        self.collections.running = Some(op.clone());
        let inbox = self.inbox.clone();
        self.runner.run(
            "collections",
            Box::new(move || {
                let (outcome, list) = catch_job(|| run(&store, &op), |message| (Err(message), None));
                inbox.send(MainEvent::Collections(CollectionsEvent::Done { outcome, list }));
            }),
        );
    }

    pub(super) fn handle_collections_event(&mut self, event: CollectionsEvent) -> ChangeSet {
        let (outcome, list) = match event {
            CollectionsEvent::GateFree => {
                self.collections.waiting_gate = false;
                self.start_collection_job();
                return ChangeSet::default();
            }
            CollectionsEvent::Done { outcome, list } => (outcome, list),
        };
        let Some(op) = self.collections.running.take() else {
            return ChangeSet::default();
        };
        let marked = self.in_quick_collection();
        self.workspace.collections_rev = self.workspace.collections_rev.wrapping_add(1);
        if let Some(list) = list {
            self.collections.replace(list);
        }
        let mut result = ChangeSet {
            metadata: marked != self.in_quick_collection(),
            // Rust-only (W9): the panel shows the list that was just read, also when nothing else changed.
            workspace: self.workspace_layout_on(),
            ..ChangeSet::default()
        };
        // Before the status of the job, which the next photo would else clear.
        result.merge(self.drop_left_members());
        match outcome {
            Ok(done) => result.merge(self.collection_done(&op, done)),
            Err(detail) if op == CollectionOp::Load => {
                self.log
                    .error(&format!("Collections could not be read: {detail}"), None);
            }
            Err(detail) => {
                if let CollectionOp::Add(batch) = &op {
                    self.note_nothing_to_undo(batch.stamp);
                }
                // What was not taken out is offered once more.
                if let CollectionOp::Remove(batch) = &op {
                    self.collections.undo.offer_again(batch.clone());
                }
                result.merge(self.report_collection_failure(&detail));
            }
        }
        self.start_collection_job();
        // Before anything can release a waiter: a waiting close must not run under the dialog.
        self.show_close_failures();
        // A file action or an Undo may have waited for this toggle.
        if matches!(
            self.after_writes,
            Some(AfterWrites::FileTurn { .. } | AfterWrites::Undo { .. })
        ) {
            result.merge(self.resume_after_writes());
            result.merge(self.run_parked());
        }
        self.release_idle_waiters();
        result
    }

    fn collection_done(&mut self, op: &CollectionOp, done: CollectionDone) -> ChangeSet {
        match (op, &done) {
            (CollectionOp::Toggle { name, photo, .. }, CollectionDone::Added | CollectionDone::Removed) => {
                let added = done == CollectionDone::Added;
                let text = self.with_ctx(|ctx| {
                    let code = ctx.texts.code();
                    let name = display_name(name, code);
                    let file = get_file_name(photo);
                    let sentence = if added {
                        FeatureText::CollectionAdded { name: &name, file }
                    } else {
                        FeatureText::CollectionRemoved { name: &name, file }
                    };
                    text_for(code, sentence)
                });
                self.set_status_text(&text)
            }
            (CollectionOp::Add(batch), CollectionDone::AddedNew(new)) => self.collection_batch_added(batch, new),
            (CollectionOp::Remove(batch), CollectionDone::Nothing) => self.collection_batch_removed(batch),
            (
                CollectionOp::Toggle { name, .. }
                | CollectionOp::Rename { from: name, .. }
                | CollectionOp::Add(CollectionBatch { name, .. })
                | CollectionOp::Remove(CollectionBatch { name, .. }),
                CollectionDone::Gone,
            ) => {
                if let CollectionOp::Add(batch) = op {
                    self.note_nothing_to_undo(batch.stamp);
                }
                let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::CollectionGone { name }));
                self.set_failure_status(&text)
            }
            (CollectionOp::Create { name } | CollectionOp::Rename { to: name, .. }, CollectionDone::NameTaken) => {
                self.show_name_taken(name)
            }
            (CollectionOp::Rename { from, to }, _) => {
                self.library.rename_shown_collection(from, to);
                self.follow_collection_in_searches(from, to);
                self.collections.undo.rename(from, to);
                self.follow_list_rename(ListOf::Collection, from, to)
            }
            (CollectionOp::Delete { name }, _) => {
                self.collections.undo.forget(name);
                if self.list_is_of(ListOf::Collection, name) {
                    self.leave_list_view()
                } else if self
                    .library_collection()
                    .is_some_and(|shown| eq_ignore_case(shown, name))
                {
                    self.show_collection(None)
                } else {
                    ChangeSet::default()
                }
            }
            _ => ChangeSet::default(),
        }
    }

    fn show_name_taken(&mut self, name: &str) -> ChangeSet {
        let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::CollectionExists { name }));
        self.set_failure_status(&text)
    }

    pub(super) fn report_collection_failure(&mut self, detail: &str) -> ChangeSet {
        let text = self.note_collection_failure(detail);
        self.set_failure_status(&text)
    }

    /// Logs the failure and keeps it for a deferred close; the status line is left to the caller.
    fn note_collection_failure(&mut self, detail: &str) -> String {
        let shown = self.store_detail(detail, "collections.json");
        let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::CollectionsNotSaved { detail: &shown }));
        self.log.error(&format!("{text} [{detail}]"), None);
        if self.close_deferred.get() {
            self.close_failures.push(text.clone());
        }
        text
    }

    /// What a file action could not write to the stores (collections, stacks and versions), told once the action is
    /// over so that its own status line does not cover it. One status line holds every kind: the last of one must not
    /// hide the others.
    pub(super) fn report_follow_failures(&mut self) -> ChangeSet {
        if self.active_gate_turn.is_some() {
            return ChangeSet::default();
        }
        let mut collections = None;
        for detail in self.file_action_controller.take_collection_failures() {
            collections = Some(self.note_collection_failure(&detail));
        }
        let stacks = self.note_stack_follow_failures();
        let versions = self.note_version_follow_failures();
        let told: Vec<String> = [collections, stacks, versions].into_iter().flatten().collect();
        if told.is_empty() {
            return ChangeSet::default();
        }
        let result = self.set_failure_status(&told.join("\n"));
        self.show_close_failures();
        result
    }

    /// A change is not written yet, or a `B` key still waits for its photo.
    pub(super) fn collections_outstanding(&self) -> bool {
        self.collections.writing()
            || self
                .deferred
                .iter()
                .any(|(_, command)| matches!(command, Deferred::ToggleQuickCollection))
    }

    /// Keeps a window-close waiter until the writes are done.
    pub(super) fn hold_for_collections(&self, waiter: UiAction) {
        self.collections.idle_waiters.borrow_mut().push(waiter);
    }

    pub(super) fn release_collection_waiters(&mut self) {
        if self.collections_outstanding() {
            return;
        }
        let waiters = std::mem::take(&mut *self.collections.idle_waiters.borrow_mut());
        for waiter in waiters {
            self.when_file_action_idle(waiter);
        }
    }

    /// What the collections submenu shows now; `None` without a store or a photo. Reads no file.
    pub fn collection_menu_state(&self) -> Option<CollectionMenuState> {
        if self.basic_mode() {
            return None;
        }
        self.collections.store.as_ref()?;
        // A shown list with nothing left to show still needs its way back.
        let photo = match self.action_source() {
            Some(photo) => photo,
            None if self.is_list_view() => String::new(),
            None => return None,
        };
        let mine: Vec<String> = self
            .photo_paths(&photo)
            .iter()
            .map(|path| ignore_case_key(path))
            .collect();
        Some(CollectionMenuState {
            language: self.with_ctx(|ctx| ctx.texts.code().to_owned()),
            photo,
            folder_epoch: self.folder_load_epoch,
            can_show: self.library.has_index(),
            items: self.collection_items(&mine),
            open_all: self.workspace.store.is_some() || self.workspace_layout_on(),
            classic: !self.workspace_layout_on(),
            list_shown: self.is_list_view() && self.found_search_name().is_none(),
        })
    }

    /// Rust-only (W9): the collections for the panel, which needs no photo; `None` without a store or a folder. Reads
    /// no file.
    pub fn collection_list(&self) -> Option<CollectionList> {
        self.collections.store.as_ref()?;
        // A shown collection stays listed even with nothing left to show, so that it can be left.
        if !self.has_images() && self.library_collection().is_none() && !self.is_list_view() {
            return None;
        }
        Some(CollectionList {
            folder_epoch: self.folder_load_epoch,
            can_show: self.library.has_index(),
            // A search result is run again and left in the panel of the saved filters.
            list_shown: self.is_list_view() && self.found_search_name().is_none(),
            items: self.collection_items(&[]),
        })
    }

    /// Rust-only (W9): the photo on screen and whether it is in the Quick Collection; `None` without a store or a photo.
    pub fn quick_collection_mark(&self) -> Option<(String, bool)> {
        self.collections.store.as_ref()?;
        let photo = self.action_source()?;
        Some((photo, self.in_quick_collection()))
    }

    /// Every collection, the Quick Collection first; `mine` are the keys of the files of the photo asked about.
    fn collection_items(&self, mine: &[String]) -> Vec<CollectionItem> {
        // Shown photos are found by their position; only the hidden ones need their keys. Without any member every
        // count is zero.
        let hidden: Vec<Vec<String>> = if self.collections.any_member() {
            self.catalog.hidden_entries().iter().map(entry_keys).collect()
        } else {
            Vec::new()
        };
        let shown = self.library_collection();
        let item = |name: &str| {
            let members = self.collections.members(name);
            let has = |keys: &[String]| members.is_some_and(|members| keys.iter().any(|key| members.contains(key)));
            // A capture pair is one photo, whichever of its files are members.
            let visible: HashSet<i32> = members
                .into_iter()
                .flatten()
                .map(|key| self.catalog.index_of(key))
                .filter(|&at| at >= 0)
                .collect();
            CollectionItem {
                name: name.to_owned(),
                member: has(mine),
                in_folder: visible.len() + hidden.iter().filter(|keys| has(keys)).count(),
                shown: shown.is_some_and(|shown| eq_ignore_case(shown, name)),
            }
        };
        let mut items = vec![item(QUICK_COLLECTION)];
        items.extend(
            self.collections
                .list
                .iter()
                .filter(|(collection, _)| !eq_ignore_case(&collection.name, QUICK_COLLECTION))
                .map(|(collection, _)| item(&collection.name)),
        );
        items
    }

    /// An entry of that submenu was chosen, for the `photo` and the folder load it was built from.
    pub fn apply_collection_action(&mut self, photo: &str, folder_epoch: i64, action: &CollectionAction) -> ChangeSet {
        if folder_epoch != self.folder_load_epoch || !self.collections_enabled() {
            return ChangeSet::default();
        }
        match action {
            CollectionAction::Toggle(name) => {
                if !self.deferred.is_empty() || self.action_source().as_deref() != Some(photo) {
                    return self.show_action_not_run();
                }
                self.toggle_in_collection(name)
            }
            CollectionAction::Show(name) => self.show_collection(name.clone()),
            CollectionAction::OpenAll(name) => {
                // Classic has no list: the layout that has one is switched on first, as the menu entry says.
                let mut result = ChangeSet::default();
                if !self.workspace_layout_on() && self.workspace.store.is_some() {
                    result.merge(self.switch_layout());
                }
                result.merge(self.open_collection_everywhere(name));
                result
            }
            CollectionAction::RunAgain => self.run_list_again(),
            CollectionAction::LeaveList => self.leave_list_view(),
            CollectionAction::New => {
                let (mut changes, name) = self.ask_collection_name(FeatureText::NewCollectionTitle, "");
                match name {
                    Some(name) if is_quick_name(&name) => changes.merge(self.show_name_taken(&name)),
                    Some(name) => self.queue_collection_op(CollectionOp::Create { name }),
                    None => {}
                }
                changes
            }
            CollectionAction::Rename(from) if !is_quick_name(from) => {
                let (mut changes, to) = self.ask_collection_name(FeatureText::RenameCollection, from);
                match to {
                    Some(to) if is_quick_name(&to) => changes.merge(self.show_name_taken(&to)),
                    Some(to) if to != *from => {
                        self.queue_collection_op(CollectionOp::Rename { from: from.clone(), to });
                    }
                    _ => {}
                }
                changes
            }
            CollectionAction::Delete(name) if !is_quick_name(name) => {
                let (title, question) = self.with_ctx(|ctx| {
                    let code = ctx.texts.code();
                    (
                        text_for(code, FeatureText::DeleteCollection),
                        text_for(code, FeatureText::DeleteCollectionQuestion { name }),
                    )
                });
                // Rust-only: a slideshow ends before the question covers it.
                let changes = self.slideshow_stop_for_dialog();
                if self.dialog_service.show_confirmation(&title, &question) {
                    self.queue_collection_op(CollectionOp::Delete { name: name.clone() });
                }
                changes
            }
            CollectionAction::Rename(_) | CollectionAction::Delete(_) => ChangeSet::default(),
        }
    }

    /// The name typed, if any, and what the end of a slideshow changed.
    fn ask_collection_name(&mut self, title: FeatureText<'_>, initial: &str) -> (ChangeSet, Option<String>) {
        let (title, label) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            (text_for(code, title), text_for(code, FeatureText::CollectionNameLabel))
        });
        // Rust-only: a slideshow ends before the box covers it.
        let changes = self.slideshow_stop_for_dialog();
        let typed = self.dialog_service.prompt_text(&title, &label, initial);
        (changes, typed.and_then(|typed| clean_name(&typed)))
    }
}
