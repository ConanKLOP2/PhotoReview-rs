//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, L5): applying and clearing the filtered or sorted view of
//! the open folder, and the metadata index it reads from.
//!
//! - A requested view is applied once, when the index has every value it needs and no folder load, Explorer order or
//!   file action is running. A photo re-rated out of it stays until it is applied again.
//! - Opening or reloading a folder drops the request and the values read; nothing is saved between sessions.
//! - A view that a file action emptied comes back when the action ends with the photo still there (it failed).
//! - A photo an Undo brings back into a sorted view that never ordered it moves to its sorted place.
//! - File commands and held keys that waited when the view was cleared or dropped are discarded: they were meant for
//!   the photo of the old view.
//! - A collection (L8) is one more condition of the view, together with the filter; it is not part of `Filter`.
//! - A saved filter is another such condition. One that matches no photo leaves the view as it was.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use pr_core::abstractions::UiAction;
use pr_core::catalog::types::CatalogEntry;
use pr_core::catalog::view_state::ViewOutcome;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::collections::CollectionStore;
use pr_core::library::index::LibraryFollow;
use pr_core::library::meta::{FlagValue, PhotoMeta, XmpMeta};
use pr_core::library::query::{CollectionIndex, Query, Rule};
use pr_core::library::view::{Filter, MatchState, SortKey, SortSpec, facet_counts_of, plan_view};
use pr_core::metadata::{Label, LabelNames, XmpChange, metadata_key};
use pr_core::text::eq_ignore_case;

use super::rating::AfterWrites;
use super::searches::{ActiveSearch, match_entry};
use super::state::{ChangeSet, EventStatus, MainEvent, MainProperty, MainViewModel};
use crate::coordinators::metadata_index::{IndexEvent, MetadataIndex, MetadataSource, Needs, PreloadGate};
use crate::coordinators::presenter::state::PresentRequest;
use crate::coordinators::zoom_detail::catch_job;
use crate::input::feature_keys::FeatureKey;
use crate::input::key_id::KeyId;
use crate::input::primitives::KeyModifiers;
use crate::input::review_command::ReviewCommand;
use crate::input::shortcut_router::{RouteState, ShortcutRouter};
use crate::localization::feature_texts::{FeatureText, text_for};
use crate::localization::find_texts;
use crate::localization::search_texts::{self, SearchText};
use crate::menus::collections::display_name;
use crate::menus::library::{LibraryAction, LibraryMenuState, shorten};

/// The rejected photos of the folder or list.
#[derive(Debug)]
pub(super) struct RejectedPhotos {
    /// Those the list shows, in shown order.
    pub(super) shown: Vec<String>,
    /// How many a filter or a collapsed stack hides.
    pub(super) hidden: usize,
}

#[derive(Debug)]
struct ViewRequest {
    filter: Filter,
    sort: Option<SortSpec>,
    /// Only the photos of this collection.
    collection: Option<String>,
    /// Only the photos this saved filter matches.
    search: Option<ActiveSearch>,
    /// While a request waits: the view on screen, which stays when a saved filter matches no photo.
    previous: Option<Box<ViewRequest>>,
    applied: bool,
    /// Set when the view comes back after a failed action: the photo to stand on when it is applied. The status
    /// line, which tells the failure, is then kept.
    restore: Option<String>,
    /// The order of a list that just opened: the status line, which counts its photos, is kept.
    keep_status: bool,
}

impl ViewRequest {
    fn needs(&self) -> Needs {
        let sort = self.sort.map(|sort| sort.key);
        let search = self
            .search
            .as_ref()
            .map(|search| search.query.needs())
            .unwrap_or_default();
        Needs {
            exif: search.exif
                || self.filter.needs_exif()
                || matches!(
                    sort,
                    Some(SortKey::CaptureDate | SortKey::Iso | SortKey::Camera | SortKey::Lens)
                ),
            xmp: search.xmp || self.filter.needs_xmp() || sort == Some(SortKey::Rating),
        }
    }

    fn needs_collections(&self) -> bool {
        self.collection.is_some()
            || self
                .search
                .as_ref()
                .is_some_and(|search| search.query.needs().collections)
    }

    fn follow_collection(&mut self, from: &str, to: &str) {
        if let Some(name) = self.collection.as_mut()
            && eq_ignore_case(name, from)
        {
            to.clone_into(name);
        }
        for rule in self.search.iter_mut().flat_map(|search| &mut search.query.rules) {
            if let Rule::Collection(name) = rule
                && eq_ignore_case(name, from)
            {
                to.clone_into(name);
            }
        }
        if let Some(previous) = self.previous.as_mut() {
            previous.follow_collection(from, to);
        }
    }

    fn follow_search(&mut self, from: &str, to: &str) {
        if let Some(search) = self.search.as_mut()
            && eq_ignore_case(&search.name, from)
        {
            to.clone_into(&mut search.name);
        }
        if let Some(previous) = self.previous.as_mut() {
            previous.follow_search(from, to);
        }
    }
}

/// The view asked for and the index of one window.
#[derive(Default)]
pub(super) struct LibraryState {
    index: Option<MetadataIndex>,
    view: Option<ViewRequest>,
    /// The view a running action emptied, with the image paths of the photo it removed.
    dropped: Option<(Vec<String>, ViewRequest)>,
    /// The same for a batch that deleted every shown photo: kept for its Undo.
    parked: Option<(Vec<String>, ViewRequest)>,
    /// The last view matched no photo and was dropped.
    no_match: bool,
    /// Rust-only: files arrived in a followed folder; a filtered view still has to show the ones it matches.
    arrived: bool,
    /// Counts the reports of the index, to tell the filter panel about the progress now and then.
    events: u64,
    /// `events` when the panel was last told to count again.
    counted_events: u64,
    /// Changes when the keywords of the folder may be others. Not for a rating, flag or label key: counting them walks
    /// the whole folder.
    keywords_rev: u64,
    /// What the index of the library folders does not hold yet.
    follow: Option<Arc<LibraryFollow>>,
    /// Window-close waiters kept until it is written.
    close_waiters: RefCell<Vec<UiAction>>,
}

fn has_keywords(index: &MetadataIndex, photo: &str) -> bool {
    index
        .meta_cow(photo)
        .xmp
        .ready()
        .is_some_and(|xmp| !xmp.keywords.is_empty())
}

/// Most name parts one search keeps: a pasted list of a client's picks.
const MAX_NAME_PARTS: usize = 500;

/// The typed text as name parts: cut at white space, commas and semicolons, each once.
fn name_parts(typed: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    for part in typed.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        if !part.is_empty() && parts.len() < MAX_NAME_PARTS && !parts.iter().any(|known| eq_ignore_case(known, part)) {
            parts.push(part.to_owned());
        }
    }
    parts
}

/// The filter panel is told about the reading after this many photos: each time it walks the whole folder.
const PROGRESS_STEP: u64 = 64;

impl LibraryState {
    pub(super) fn index_busy(&self) -> bool {
        self.index.as_ref().is_some_and(MetadataIndex::is_busy)
    }

    /// Another folder (or a reload, or the window closing): drop the request and stop reading.
    pub(super) fn reset(&mut self) {
        self.view = None;
        self.dropped = None;
        self.parked = None;
        self.arrived = false;
        self.no_match = false;
        if let Some(index) = self.index.as_mut() {
            index.reset();
        }
    }

    fn note_words(&mut self) {
        self.keywords_rev = self.keywords_rev.wrapping_add(1);
    }

    /// A batch left nothing of the view it emptied: only its Undo can bring that view back.
    pub(super) fn park_dropped_view(&mut self) {
        if let Some(dropped) = self.dropped.take() {
            self.parked = Some(dropped);
        }
    }

    /// The Undo put photos back: the view they emptied waits for them again.
    pub(super) fn unpark_dropped_view(&mut self) {
        if let Some(parked) = self.parked.take()
            && self.view.is_none()
        {
            self.dropped = Some(parked);
        }
    }

    /// The filter panel was told to count again.
    pub(super) fn note_counted(&mut self) {
        self.counted_events = self.events;
    }

    /// The index reported since: a value noted over a sidecar that was unread then may count only now.
    pub(super) fn reported_since_count(&self) -> bool {
        self.events != self.counted_events
    }

    pub(super) fn has_index(&self) -> bool {
        self.index.is_some()
    }

    /// The shown collection was renamed: the view keeps showing it.
    pub(super) fn rename_shown_collection(&mut self, from: &str, to: &str) {
        self.requests_mut()
            .for_each(|request| request.follow_collection(from, to));
    }

    /// The same for a renamed saved filter.
    pub(super) fn rename_shown_search(&mut self, from: &str, to: &str) {
        self.requests_mut().for_each(|request| request.follow_search(from, to));
    }

    /// The view asked for and those that wait to come back.
    fn requests_mut(&mut self) -> impl Iterator<Item = &mut ViewRequest> {
        let shown = self.view.as_mut();
        let waiting = self.dropped.iter_mut().chain(self.parked.iter_mut());
        shown.into_iter().chain(waiting.map(|(_, request)| request))
    }

    /// The sidecar values of the workspace cells (W7), on the badge lane.
    pub(super) fn request_badges<'a>(&mut self, photos: impl IntoIterator<Item = &'a str>) {
        if let Some(index) = self.index.as_mut() {
            index.request_badges(photos);
        }
    }

    /// What the index knows of `photo`, with the label its text stands for; `None` until its sidecar was read.
    pub(super) fn badge_values(&self, photo: &str) -> Option<(XmpMeta, Option<Label>)> {
        let index = self.index.as_ref()?;
        let meta = index.meta_cow(photo);
        let xmp = meta.xmp.ready()?;
        let label = xmp.label.as_deref().and_then(|text| index.label_of(text));
        Some((xmp.clone(), label))
    }

    /// A rating, flag or label key was accepted for `photo`.
    pub(super) fn note_change(&mut self, photo: &str, change: &XmpChange) {
        if let Some(index) = self.index.as_mut() {
            index.note_change(photo, change);
        }
    }

    /// The write of `change` succeeded and nothing newer waits.
    pub(super) fn settle_change(&mut self, photo: &str, change: &XmpChange) {
        if let Some(index) = self.index.as_mut() {
            index.settle_change(photo, change);
        }
    }

    /// Rust-only: see `arrived`.
    pub(super) fn note_arrivals(&mut self) {
        self.arrived = true;
    }

    /// `photo` was deleted or moved away; see [`MetadataIndex::forget_removed`].
    pub(super) fn forget_removed(&mut self, photo: &str, keep_changes: bool) {
        if let Some(index) = self.index.as_mut() {
            let had_words = has_keywords(index, photo);
            index.forget_removed(photo, keep_changes);
            if had_words {
                self.note_words();
            }
        }
    }

    /// The JPEG switch (R7b), see [`MetadataIndex::set_embedded`].
    pub(super) fn set_embedded(&mut self, on: bool) {
        if let Some(index) = self.index.as_mut() {
            index.set_embedded(on);
        }
    }

    /// Take before values are read elsewhere for [`fill`](Self::fill).
    pub(super) fn write_mark(&self) -> u64 {
        self.index.as_ref().map_or(0, MetadataIndex::write_mark)
    }

    /// Takes over values a library search read, see [`MetadataIndex::fill`].
    pub(super) fn fill<'a>(
        &mut self,
        since: u64,
        names: LabelNames,
        photos: impl IntoIterator<Item = (&'a str, &'a PhotoMeta)>,
    ) {
        if let Some(index) = self.index.as_mut() {
            index.fill(since, names, photos);
        }
    }

    /// Files were renamed: what this window noted follows them.
    pub(super) fn retarget(&mut self, renames: &PathKeyMap) {
        if let Some(index) = self.index.as_mut() {
            index.retarget(renames);
        }
    }
}

impl MainViewModel {
    /// Connect the metadata index of this window: the reader of EXIF and sidecar values, and the preload it yields to.
    /// Once, before the first key; without it no view can be applied. Nothing is read until a view asks.
    pub fn set_metadata_index(&mut self, source: Arc<dyn MetadataSource>, gate: Arc<dyn PreloadGate>) {
        let inbox = self.inbox.clone();
        self.library.index = Some(MetadataIndex::new(
            source,
            gate,
            Arc::clone(&self.runner),
            move |event| inbox.send(MainEvent::Index(event)),
        ));
        self.library.set_embedded(self.jpeg_xmp);
    }

    /// Connect the collection store: its members follow moves, renames and their undo (L7). Once, before the first key.
    pub fn set_collection_store(&mut self, store: Arc<CollectionStore>) {
        self.collections.connect(Arc::clone(&store));
        self.file_action_controller.set_collection_store(store);
    }

    /// Connect the index of the library folders: it follows moves, renames, their undo and written values. It is
    /// written at the end of a batch, when another folder or list opens and before a window close. Once, before the
    /// first key.
    pub fn set_library_follow(&mut self, follow: Arc<LibraryFollow>) {
        self.file_action_controller
            .set_library_follow(Arc::clone(&follow), Arc::clone(&self.runner));
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.set_library_follow(Arc::clone(&follow));
        }
        self.roots.set_follow(Arc::clone(&follow));
        self.library.follow = Some(follow);
    }

    pub(super) fn library_follow(&self) -> Option<&Arc<LibraryFollow>> {
        self.library.follow.as_ref()
    }

    /// Writes what the index does not hold yet, on a worker.
    pub(super) fn flush_library_follow(&self) {
        let Some(follow) = self.library_follow() else {
            return;
        };
        // Another window may have added a folder to the library.
        follow.forget_outside();
        if follow.is_outstanding() {
            self.spawn_library_flush();
        }
    }

    /// One flush job, which reports [`MainEvent::LibraryFollowed`] also when nothing is left to write: a mark on another
    /// job may forget the last noted change at any moment.
    fn spawn_library_flush(&self) {
        let Some(follow) = self.library.follow.clone() else {
            return;
        };
        let inbox = self.inbox.clone();
        let log = Arc::clone(&self.log);
        self.runner.run(
            "library-follow",
            Box::new(move || {
                catch_job(
                    || follow.flush(),
                    |text| log.error(&format!("The library index was not written: {text}"), None),
                );
                inbox.send(MainEvent::LibraryFollowed);
            }),
        );
    }

    /// Keeps a window-close waiter until the index is written; `Err` gives it back when there is nothing to wait for.
    /// Under a held gate the action may still add to it, so the question is asked again once the gate is free.
    pub(super) fn hold_for_library_follow(&self, waiter: UiAction) -> Result<(), UiAction> {
        let Some(follow) = &self.library.follow else {
            return Err(waiter);
        };
        let held = self.file_action_gate.is_held();
        if !held && !follow.is_outstanding() {
            return Err(waiter);
        }
        self.library.close_waiters.borrow_mut().push(waiter);
        if held {
            let inbox = self.inbox.clone();
            self.file_action_gate
                .when_released(Box::new(move || inbox.send(MainEvent::LibraryFollowed)));
        } else {
            self.spawn_library_flush();
        }
        Ok(())
    }

    pub(super) fn on_library_followed(&mut self) -> ChangeSet {
        let waiters = std::mem::take(&mut *self.library.close_waiters.borrow_mut());
        for waiter in waiters {
            self.when_file_action_idle(waiter);
        }
        self.check_followed_roots();
        ChangeSet::default()
    }

    /// A filter or sort can be asked for: there is an index and a photo. Walks nothing.
    pub fn library_available(&self) -> bool {
        self.library.index.is_some() && self.catalog.count() > 0
    }

    /// The last view matched no photo, so every photo is shown again.
    pub fn library_no_match(&self) -> bool {
        self.library.no_match
    }

    /// Ticks, counts or the reading progress changed: the filter panel reads them again.
    pub(super) fn note_library_values(&mut self, result: &mut ChangeSet) {
        self.workspace.library_rev = self.workspace.library_rev.wrapping_add(1);
        self.library.note_counted();
        result.workspace |= self.workspace_layout_on();
    }

    /// The filter and sort that are applied or still waiting to be.
    pub fn library_view(&self) -> Option<(&Filter, Option<SortSpec>)> {
        self.library
            .view
            .as_ref()
            .filter(|request| !request.applied || self.catalog.view_active())
            .map(|request| (&request.filter, request.sort))
    }

    /// The collection the view shows, or waits to show.
    pub fn library_collection(&self) -> Option<&str> {
        self.library
            .view
            .as_ref()
            .filter(|request| !request.applied || self.catalog.view_active())
            .and_then(|request| request.collection.as_deref())
    }

    /// True while a requested view waits for the index, a folder load or a file action.
    pub fn is_library_view_pending(&self) -> bool {
        self.library.view.as_ref().is_some_and(|request| !request.applied)
    }

    /// Show the photos that match `filter`, in `sort` order (`None`: folder order). Applied at once when everything it
    /// needs is known and nothing runs, else later. A shown collection stays; without one, an empty filter without a
    /// sort is [`Self::clear_library_view`].
    pub fn apply_library_view(&mut self, filter: Filter, sort: Option<SortSpec>) -> ChangeSet {
        let collection = self.library_collection().map(str::to_owned);
        let search = self.active_search().cloned();
        self.request_view(filter, sort, collection, search)
    }

    /// The order a list that just came was saved with. What was asked for while it loaded goes first. `try_apply_view`
    /// applies it when the load is over.
    pub(super) fn sort_opened_list(&mut self, sort: SortSpec) {
        if self.library.index.is_none() || self.library.view.is_some() {
            return;
        }
        self.library.view = Some(ViewRequest {
            filter: Filter::default(),
            sort: Some(sort),
            collection: None,
            previous: None,
            search: None,
            applied: false,
            restore: None,
            keep_status: true,
        });
    }

    /// Rust-only: like [`Self::sort_opened_list`] for the view kept across folders. True when values must be read
    /// first.
    pub(super) fn queue_kept_view(&mut self, filter: Filter, sort: Option<SortSpec>) -> bool {
        if self.library.index.is_none() || self.library.view.is_some() || (filter.is_empty() && sort.is_none()) {
            return false;
        }
        let request = ViewRequest {
            filter,
            sort,
            collection: None,
            previous: None,
            search: None,
            applied: false,
            restore: None,
            keep_status: false,
        };
        let needs = request.needs();
        self.library.view = Some(request);
        needs.exif || needs.xmp
    }

    /// The saved filter the view shows, or waits to show.
    pub fn library_search(&self) -> Option<&str> {
        self.active_search().map(|search| search.name.as_str())
    }

    pub(super) fn active_search(&self) -> Option<&ActiveSearch> {
        self.library
            .view
            .as_ref()
            .filter(|request| !request.applied || self.catalog.view_active())
            .and_then(|request| request.search.as_ref())
    }

    /// Shows only the photos of a saved filter, in its order or else the one of now; the ticks and the collection of
    /// the view are taken back, as it was saved with them. `None` leaves the shown one and keeps everything else.
    pub(super) fn show_search(&mut self, search: Option<(ActiveSearch, Option<SortSpec>)>) -> ChangeSet {
        let (filter, sort) = self
            .library_view()
            .map(|(filter, sort)| (filter.clone(), sort))
            .unwrap_or_default();
        match search {
            Some((search, own)) => self.request_view(Filter::default(), own.or(sort), None, Some(search)),
            None => {
                let collection = self.library_collection().map(str::to_owned);
                self.request_view(filter, sort, collection, None)
            }
        }
    }

    /// Show only the photos of the collection `name` (`None`: of any), under the filter and sort of now.
    pub fn show_collection(&mut self, name: Option<String>) -> ChangeSet {
        let (filter, sort) = self
            .library_view()
            .map(|(filter, sort)| (filter.clone(), sort))
            .unwrap_or_default();
        let search = self.active_search().cloned();
        self.request_view(filter, sort, name, search)
    }

    fn request_view(
        &mut self,
        filter: Filter,
        sort: Option<SortSpec>,
        collection: Option<String>,
        search: Option<ActiveSearch>,
    ) -> ChangeSet {
        // Rust-only: a library search that still runs would replace the view asked for now.
        let mut stopped = self.cancel_library_search();
        if filter.is_empty() && sort.is_none() && collection.is_none() && search.is_none() {
            stopped.merge(self.clear_library_view());
            return stopped;
        }
        if self.library.index.is_none() {
            return stopped;
        }
        // A newer view: an Undo must not replace it by the one a batch emptied.
        self.library.parked = None;
        let before = self.library_collection().map(str::to_owned);
        self.library.dropped = None;
        self.library.no_match = false;
        let previous = match self.library.view.take() {
            Some(view) if view.applied => Some(Box::new(view)),
            Some(view) => view.previous,
            None => None,
        };
        self.library.view = Some(ViewRequest {
            filter,
            sort,
            collection,
            previous,
            search,
            applied: false,
            restore: None,
            keep_status: false,
        });
        self.request_view_values();
        let mut result = stopped;
        result.merge(self.try_apply_view());
        self.note_shown_collection(before.as_deref(), &mut result);
        // A request that waits changes no list; its tick must still appear.
        self.note_library_values(&mut result);
        result
    }

    /// Rust-only (W9): the collections panel marks the shown collection, also one that still waits for its view. Such a
    /// request can be set or dropped with the list of photos unchanged: the panel is read again for it.
    fn note_shown_collection(&mut self, before: Option<&str>, result: &mut ChangeSet) {
        if before != self.library_collection() {
            self.workspace.collections_rev = self.workspace.collections_rev.wrapping_add(1);
            result.workspace |= self.workspace_layout_on();
        }
    }

    /// Show every photo again in folder order; the photo on screen stays. What was read stays known.
    pub fn clear_library_view(&mut self) -> ChangeSet {
        let mut result = self.cancel_library_search();
        let before = self.library_collection().map(str::to_owned);
        self.library.no_match = false;
        self.library.parked = None;
        result.merge(self.drop_library_view());
        // Rust-only: the stacks fold the list of all photos again.
        result.merge(self.sync_stacks());
        self.note_shown_collection(before.as_deref(), &mut result);
        self.note_library_values(&mut result);
        result
    }

    fn drop_library_view(&mut self) -> ChangeSet {
        // A request that still waits changed no list: the commands behind it are not for a view.
        let had_view = self
            .library
            .view
            .take()
            .is_some_and(|request| request.applied || request.previous.is_some());
        self.library.dropped = None;
        self.features.stacks.forget_filter();
        // Without an applied request only the stacks fold the list, and that is not a view to clear.
        if !had_view || !self.catalog.clear_view() {
            return ChangeSet::default();
        }
        let discarded = self.discard_waiting_commands();
        let mut result = self.present_changed_view();
        if discarded {
            result.merge(self.show_action_not_run());
        }
        result
    }

    /// What the "Filter and sort" submenu shows now; `None` without an index or a photo. Reads no file.
    pub fn library_menu_state(&self) -> Option<LibraryMenuState> {
        if self.basic_mode() {
            return None;
        }
        let index = self.library.index.as_ref()?;
        if self.catalog.count() == 0 {
            return None;
        }
        // Base order: it decides which spelling of a camera, lens or label is shown.
        let entries = self.catalog.base_entry_refs();
        let (filter, sort) = self
            .library_view()
            .map(|(filter, sort)| (filter.clone(), sort))
            .unwrap_or_default();
        Some(LibraryMenuState {
            total: entries.len(),
            // The photos a collapsed stack folds away are not filtered out.
            shown: self
                .catalog
                .stack_groups()
                .iter()
                .fold(self.catalog.count(), |shown, group| shown + group.others.len()),
            reading: index.pending_count(),
            filter,
            sort,
            counts: facet_counts_of(entries.iter().map(|entry| Some(index.meta_cow(entry.path())))),
            rating: self.rating_enabled(),
            language: self.with_ctx(|ctx| ctx.texts.code().to_owned()),
            folder_epoch: self.folder_load_epoch,
            collection_active: self.library_collection().is_some() || self.library_search().is_some(),
            keep: self.keep_view_switch(),
            pick_key: self.pick_filter_key_free(),
        })
    }

    /// Ctrl+L still shows the picks (no binding of the user took it): the menu names it.
    fn pick_filter_key_free(&self) -> bool {
        let settings = self.settings.current();
        let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
        let state = RouteState {
            features: self.feature_keys(),
            ..self.route_state()
        };
        let routed = router.try_resolve(KeyId::L, KeyId::NONE, KeyModifiers::CONTROL, state);
        routed == Some(ReviewCommand::feature(FeatureKey::PickFilter))
    }

    /// An entry of that submenu was chosen. `folder_epoch` is the one of the state the menu was built from: after
    /// another folder (or a reload) nothing happens.
    pub fn apply_library_action(&mut self, folder_epoch: i64, action: &LibraryAction) -> ChangeSet {
        if folder_epoch != self.folder_load_epoch {
            return ChangeSet::default();
        }
        let (mut filter, mut sort) = self
            .library_view()
            .map(|(filter, sort)| (filter.clone(), sort))
            .unwrap_or_default();
        let shown = filter.clone();
        // A sort the user chose here; `None` leaves the kept one.
        let mut chosen_sort = None;
        match action {
            LibraryAction::Toggle(value) => value.toggle(&mut filter),
            LibraryAction::Sort(key) => {
                let descending = sort.is_some_and(|sort| sort.descending);
                sort = key.map(|key| SortSpec { key, descending });
                chosen_sort = Some(sort);
            }
            LibraryAction::Descending => {
                if let Some(sort) = sort.as_mut() {
                    sort.descending = !sort.descending;
                    chosen_sort = Some(Some(*sort));
                }
            }
            LibraryAction::Clear => {
                self.forget_kept_view();
                return self.clear_library_view();
            }
            LibraryAction::FindName => return self.find_by_name(),
            LibraryAction::KeepView => return self.toggle_keep_view(),
            LibraryAction::Read => {
                let needs = Needs {
                    exif: true,
                    xmp: self.rating_enabled(),
                };
                if let Some(index) = self.library.index.as_mut() {
                    let entries = self.catalog.base_entry_refs();
                    index.request(entries.into_iter().map(CatalogEntry::path), needs);
                }
                // What the cells on screen read since the last count: nothing else may report it.
                self.library.note_words();
                let mut result = ChangeSet::default();
                self.note_library_values(&mut result);
                return result;
            }
        }
        self.remember_view(&shown, &filter, chosen_sort);
        self.apply_library_view(filter, sort)
    }

    pub(super) fn pick_filter_takes(&self, key: FeatureKey) -> bool {
        key == FeatureKey::PickFilter && self.rating_enabled() && self.library_available() && !self.is_list_view()
    }

    /// Shows only the picks, under the rest of the view; pressed again it takes that condition back.
    pub(super) fn toggle_pick_filter(&mut self) -> ChangeSet {
        let (mut filter, sort) = self
            .library_view()
            .map(|(filter, sort)| (filter.clone(), sort))
            .unwrap_or_default();
        let shown = filter.clone();
        if filter.flags == [FlagValue::Pick] {
            filter.flags.clear();
        } else {
            filter.flags = vec![FlagValue::Pick];
        }
        self.remember_view(&shown, &filter, None);
        self.apply_library_view(filter, sort)
    }

    /// Asks for parts of file names and shows the photos that have one of them, under the rest of the view.
    fn find_by_name(&mut self) -> ChangeSet {
        let (filter, _) = self
            .library_view()
            .map(|(filter, sort)| (filter.clone(), sort))
            .unwrap_or_default();
        let initial = filter.names.join(" ");
        let epoch = self.folder_load_epoch;
        let code = self.language_code();
        // Rust-only: a slideshow ends before the box covers it.
        let mut result = self.slideshow_stop_for_dialog();
        let typed =
            self.dialog_service
                .prompt_text_allow_empty(&find_texts::title(&code), &find_texts::label(&code), &initial);
        // The box ran a message loop: another folder may be open, or the view changed.
        let Some(typed) = typed.filter(|_| epoch == self.folder_load_epoch) else {
            return result;
        };
        let (mut filter, sort) = self
            .library_view()
            .map(|(filter, sort)| (filter.clone(), sort))
            .unwrap_or_default();
        filter.names = name_parts(&typed);
        result.merge(self.apply_library_view(filter, sort));
        result
    }

    /// The keywords the index read in the folder, each with how many photos have it, in natural order.
    pub(crate) fn folder_keywords(&self) -> Vec<(String, usize)> {
        let Some(index) = self.library.index.as_ref() else {
            return Vec::new();
        };
        let entries = self.catalog.base_entry_refs();
        facet_counts_of(entries.iter().map(|entry| Some(index.meta_cow(entry.path()))))
            .keywords
            .into_iter()
            .filter_map(|(word, photos)| word.map(|word| (word, photos)))
            .collect()
    }

    /// Every photo of the folder, hidden ones too, with what is in memory of it, for [`Self::count_matches`]. In no
    /// particular order: a count does not depend on it. `None` without a metadata index.
    pub(super) fn counted_photos(&self) -> Option<Vec<(&CatalogEntry, Cow<'_, PhotoMeta>)>> {
        let index = self.library.index.as_ref()?;
        Some(
            self.catalog
                .all_entries()
                .map(|entry| (entry, index.meta_cow(entry.path())))
                .collect(),
        )
    }

    /// For each query the photos of `photos` it matches. `None` for no query, for one that needs a value not read yet,
    /// and for those past `budget` pairs of photo and query.
    pub(super) fn count_matches(
        &self,
        photos: &[(&CatalogEntry, Cow<'_, PhotoMeta>)],
        queries: &[Option<&Query>],
        collections: Option<&CollectionIndex>,
        budget: usize,
    ) -> Vec<Option<usize>> {
        let today = self.today();
        let mut left = budget;
        queries
            .iter()
            .map(|query| {
                let query = (*query)?;
                left = left.checked_sub(photos.len())?;
                let mut count = 0;
                for (entry, meta) in photos {
                    match match_entry(query, entry, Some(meta.as_ref()), collections, today) {
                        MatchState::Match => count += 1,
                        MatchState::NoMatch => {}
                        MatchState::Pending => return None,
                    }
                }
                Some(count)
            })
            .collect()
    }

    /// See `LibraryState::keywords_rev`.
    pub(crate) fn keyword_values_revision(&self) -> u64 {
        self.library.keywords_rev
    }

    /// The keywords the index holds for `photo`; `None` until its sidecar was read.
    pub(crate) fn indexed_keywords(&self, photo: &str) -> Option<Arc<[String]>> {
        let meta = self.library.index.as_ref()?.meta_cow(photo);
        meta.xmp.ready().map(|xmp| Arc::clone(&xmp.keywords))
    }

    /// Asks the index for the sidecars of the selected photos it does not know. False when it cannot be asked now.
    pub(crate) fn request_keyword_values(&mut self) -> bool {
        if self.library.index.is_none() || self.library.index_busy() {
            return false;
        }
        let selected = self.selected_photos();
        if let Some(index) = self.library.index.as_mut() {
            let needs = Needs { exif: false, xmp: true };
            index.request(selected.iter().map(String::as_str), needs);
        }
        true
    }

    /// The photos of the folder or list that are flagged as rejected; `None` while a flag is not read yet.
    pub(super) fn rejected_photos(&self) -> Option<RejectedPhotos> {
        let index = self.library.index.as_ref()?;
        let mut rejected = 0_usize;
        for entry in self.catalog.base_entry_refs() {
            let meta = index.meta_cow(entry.path());
            if meta.xmp.ready()?.flag == FlagValue::Reject {
                rejected += 1;
            }
        }
        let shown: Vec<String> = self
            .catalog
            .paths()
            .iter()
            .filter(|path| {
                let meta = index.meta_cow(path);
                meta.xmp.ready().is_some_and(|xmp| xmp.flag == FlagValue::Reject)
            })
            .cloned()
            .collect();
        let hidden = rejected.saturating_sub(shown.len());
        Some(RejectedPhotos { shown, hidden })
    }

    /// See [`MetadataIndex::no_longer_rejected`]; `None` without an index.
    pub(super) fn rejected_recheck(&self) -> Option<impl FnOnce(&[String]) -> Vec<String> + Send + 'static + use<>> {
        self.library.index.as_ref().map(MetadataIndex::no_longer_rejected)
    }

    /// The flags of `photos` are not what was read: forget them, also what this window noted and wrote, and read again.
    /// Only with no metadata write waiting.
    pub(super) fn reread_changed_flags(&mut self, photos: &[String]) {
        for photo in photos {
            self.library.forget_removed(photo, false);
        }
        self.reread_sidecars_of(photos);
        self.request_flags();
    }

    /// Asks the index for the sidecar of every photo, shown or hidden. False without an index.
    pub(super) fn request_flags(&mut self) -> bool {
        let Some(index) = self.library.index.as_mut() else {
            return false;
        };
        let entries = self.catalog.base_entry_refs();
        let needs = Needs { exif: false, xmp: true };
        index.request(entries.into_iter().map(CatalogEntry::path), needs);
        true
    }

    /// Asks the index for what the view needs of every photo, shown or hidden. Known values are not read again.
    fn request_view_values(&mut self) {
        let (Some(index), Some(request)) = (self.library.index.as_mut(), self.library.view.as_ref()) else {
            return;
        };
        let entries = self.catalog.base_entry_refs();
        index.request(entries.into_iter().map(CatalogEntry::path), request.needs());
    }

    /// Rust-only (R7b): where the sidecar values are read from changed: read what a view and the cells on screen need again.
    pub(super) fn reread_sidecar_values(&mut self) {
        self.library.set_embedded(self.jpeg_xmp);
        self.library.note_words();
        if self.library.view.as_ref().is_some_and(|request| request.needs().xmp) {
            self.request_view_values();
        }
        self.read_badges();
    }

    /// The index reported one photo.
    pub(super) fn handle_index_event(&mut self, event: IndexEvent) -> ChangeSet {
        let mut progress = false;
        // Asked before the report is consumed.
        let shown = self.is_cell_on_screen(event.photo());
        let mut new_names = false;
        if let Some(index) = self.library.index.as_mut() {
            new_names = index.changes_label_names(&event);
            // The badges of the cells arrive while the index is not busy: they end no reading.
            let was_busy = index.is_busy();
            if index.complete(event) {
                self.library.events = self.library.events.wrapping_add(1);
                progress = self.library.events % PROGRESS_STEP == 0 || (was_busy && !index.is_busy());
            }
        }
        self.workspace.rating_rev = self.workspace.rating_rev.wrapping_add(1);
        let mut result = self.try_apply_view();
        if progress {
            self.library.note_words();
            self.note_library_values(&mut result);
        }
        // The cells show what was read; label names colour all of them.
        result.workspace |= (shown || new_names) && self.workspace_cells_shown();
        // The grid of the second window shows badges in Classic too.
        result.features |= (shown || new_names) && self.second_cells_shown();
        result
    }

    /// The stacks may not change the list now.
    pub(super) fn list_change_blocked(&self) -> bool {
        let filtering = self.library.view.is_some();
        // A waiting view arranges the stacks itself; a restored photo takes its sorted place first.
        self.view_blocked(filtering) || self.is_library_view_pending() || (filtering && self.catalog.has_unplaced())
    }

    /// Rust-only: under a filter, a sort or folded stacks an arrival presents the list anew, which closes Compare.
    pub(super) fn arrivals_would_close_compare(&self) -> bool {
        self.multi_view_visible() && (self.library.view.is_some() || self.stacks_folding())
    }

    /// A filter, sort, collection or saved filter is applied.
    pub(super) fn filter_applied(&self) -> bool {
        self.library.view.as_ref().is_some_and(|request| request.applied)
    }

    /// Something runs that a change of the visible list must wait for.
    fn view_blocked(&self, needs_index: bool) -> bool {
        self.is_closed
            || self.pending_open.is_some()
            || self.folder_coordinator.pending_order()
            || self.file_action_gate.is_held()
            || !self.queued_file_commands.is_empty()
            || !self.deferred.is_empty()
            || (needs_index && self.library.index_busy())
            || self.catalog.count() == 0
    }

    /// The action that emptied a view is over. The photo still there (the action failed): ask for the view again.
    fn reinstate_dropped_view(&mut self) {
        if self.file_action_gate.is_held() {
            return;
        }
        let Some((gone, mut request)) = self.library.dropped.take() else {
            return;
        };
        let back = gone.into_iter().find(|path| self.catalog.index_of(path) >= 0);
        if back.is_some() && self.library.view.is_none() {
            request.applied = false;
            request.restore = back;
            self.library.view = Some(request);
        }
    }

    /// Rust-only: another program wrote a sidecar of these photos: read their values again.
    pub(super) fn reread_sidecars_of(&mut self, photos: &[String]) {
        for photo in photos {
            // What this window noted and has not written yet stays.
            self.library.forget_removed(photo, true);
        }
        if self.library.view.as_ref().is_some_and(|request| request.needs().xmp) {
            self.request_view_values();
        }
        self.read_badges();
        self.workspace.rating_rev = self.workspace.rating_rev.wrapping_add(1);
        if self
            .catalog
            .current()
            .is_some_and(|current| photos.iter().any(|photo| photo == current.path()))
        {
            self.metadata_requested = None;
            self.refresh_metadata_read();
        }
    }

    /// Puts the photos an Undo brought back at their place in a sorted view; the others stay as they are. Files that
    /// arrived in a followed folder are hidden until here: the view shows the ones it matches.
    fn place_restored(&mut self) -> ChangeSet {
        if !self.catalog.has_unplaced() || self.view_blocked(true) || self.presenter.survey().is_open() {
            return ChangeSet::default();
        }
        let applied = self.library.view.as_ref().filter(|request| request.applied);
        let sort = applied.and_then(|request| request.sort);
        // Without a sort the unfiltered order already placed them; only arrivals may still be hidden.
        if applied.is_none() || (sort.is_none() && !self.library.arrived) {
            self.catalog.take_unplaced();
            self.library.arrived = false;
            return ChangeSet::default();
        }
        // Presenting anew closes Compare: arrivals wait for the user to leave it.
        if self.library.arrived && self.multi_view_visible() {
            return ChangeSet::default();
        }
        self.request_view_values();
        if self.library.index_busy() {
            return ChangeSet::default();
        }
        let today = self.today();
        let (Some(index), Some(request)) = (self.library.index.as_ref(), self.library.view.as_ref()) else {
            return ChangeSet::default();
        };
        let entries = self.catalog.base_entries();
        let values: HashMap<&str, PhotoMeta> = entries
            .iter()
            .map(|entry| (entry.path(), index.meta(entry.path())))
            .collect();
        let plan = plan_view(&entries, |entry| values.get(entry.path()), &Filter::default(), sort);
        let order: Vec<String> = plan.visible.iter().map(|&at| entries[at].path().to_owned()).collect();
        let paths = self.catalog.take_unplaced();
        let arrived = std::mem::take(&mut self.library.arrived);
        let matched: Vec<String> = if arrived {
            let by_path: HashMap<&str, &CatalogEntry> = entries.iter().map(|entry| (entry.path(), entry)).collect();
            let search = request.search.as_ref().map(|search| &search.query);
            let collections = search
                .is_some_and(|query| query.needs().collections)
                .then(|| self.collections.index())
                .flatten();
            paths
                .iter()
                .filter(|path| self.catalog.index_of(path) < 0)
                .filter_map(|path| by_path.get(path.as_str()).copied())
                .filter(|entry| {
                    let meta = values.get(entry.path());
                    request.filter.matches_entry(entry, meta) == MatchState::Match
                        && request
                            .collection
                            .as_deref()
                            .is_none_or(|name| self.collections.holds(name, entry))
                        && search.is_none_or(|query| {
                            match_entry(query, entry, meta, collections.as_ref(), today) == MatchState::Match
                        })
                })
                .map(|entry| entry.path().to_owned())
                .collect()
        } else {
            Vec::new()
        };
        let selected = if arrived { self.held_selection() } else { Vec::new() };
        let mut changed = false;
        if !matched.is_empty() {
            let visible: Vec<String> = self
                .catalog
                .paths()
                .iter()
                .cloned()
                .chain(matched.iter().cloned())
                .collect();
            changed = matches!(self.catalog.apply_view(&visible), ViewOutcome::Applied { .. });
        }
        // Hidden photos have no place to move to, and asking for none would still renumber the list.
        let moved: Vec<String> = if sort.is_some() { &paths } else { &matched }
            .iter()
            .filter(|path| self.catalog.index_of(path) >= 0)
            .cloned()
            .collect();
        if !moved.is_empty() {
            changed |= self.catalog.place_in_view(&moved, &order);
        }
        let mut result = ChangeSet::default();
        if changed {
            // The status line tells what was undone: keep it.
            let status = self.event_status.clone();
            result = self.follow_present();
            self.event_status = status;
            result.main.insert(MainProperty::StatusText);
        }
        if !selected.is_empty() && selected.iter().all(|path| self.catalog.index_of(path) >= 0) {
            result.merge(self.select_again(&selected));
        }
        result
    }

    /// Applies the waiting view if it can be applied now; without one, places what an Undo brought back.
    pub(super) fn try_apply_view(&mut self) -> ChangeSet {
        let before = self.library_collection().map(str::to_owned);
        let mut result = self.apply_waiting_view();
        self.note_shown_collection(before.as_deref(), &mut result);
        result
    }

    fn apply_waiting_view(&mut self) -> ChangeSet {
        self.reinstate_dropped_view();
        if !self.is_library_view_pending() {
            return self.place_restored();
        }
        if self.view_blocked(true)
            || (self.library.view.as_ref().is_some_and(ViewRequest::needs_collections) && !self.collections.idle())
        {
            return ChangeSet::default();
        }
        // Photos that came or were renamed since the request are not known yet.
        self.request_view_values();
        if self.library.index_busy() {
            return ChangeSet::default();
        }
        let today = self.today();
        let (Some(index), Some(request)) = (self.library.index.as_ref(), self.library.view.as_mut()) else {
            return ChangeSet::default();
        };
        let entries = self.catalog.base_entries();
        let values: HashMap<&str, PhotoMeta> = entries
            .iter()
            .map(|entry| (entry.path(), index.meta(entry.path())))
            .collect();
        let plan = plan_view(
            &entries,
            |entry| values.get(entry.path()),
            &request.filter,
            request.sort,
        );
        let search = request.search.as_ref().map(|search| &search.query);
        let collections = search
            .is_some_and(|query| query.needs().collections)
            .then(|| self.collections.index())
            .flatten();
        let mut visible: Vec<String> = plan
            .visible
            .iter()
            .filter(|&&at| {
                request
                    .collection
                    .as_deref()
                    .is_none_or(|name| self.collections.holds(name, &entries[at]))
            })
            .filter(|&&at| {
                search.is_none_or(|query| {
                    let entry = &entries[at];
                    let meta = values.get(entry.path());
                    match_entry(query, entry, meta, collections.as_ref(), today) == MatchState::Match
                })
            })
            .map(|&at| entries[at].path().to_owned())
            .collect();
        // Rust-only: conditions that match nothing are dropped, the order asked for stays.
        let relaxed = visible.is_empty()
            && !entries.is_empty()
            && request.search.is_none()
            && request.sort.is_some()
            && (!request.filter.is_empty() || request.collection.is_some());
        if relaxed {
            request.filter = Filter::default();
            request.collection = None;
            visible = plan_view(
                &entries,
                |entry| values.get(entry.path()),
                &request.filter,
                request.sort,
            )
            .visible
            .iter()
            .map(|&at| entries[at].path().to_owned())
            .collect();
        }
        let previous = request.previous.take();
        if visible.is_empty() && request.search.is_some() {
            self.library.view = previous.map(|previous| *previous);
            let text = self.with_ctx(|ctx| search_texts::text(ctx.texts.code(), SearchText::NoMatch));
            let mut result = self.set_status_text(&text);
            self.note_library_values(&mut result);
            return result;
        }
        request.applied = true;
        // The whole view is planned here, arrivals included.
        self.library.arrived = false;
        let restore = request.restore.take();
        let keep_status = std::mem::take(&mut request.keep_status) || restore.is_some();
        let status = keep_status.then(|| self.event_status.clone());
        if let Some(photo) = &restore {
            let at = self.catalog.index_of(photo);
            self.catalog.set_current(at);
        }
        let current = restore.or_else(|| self.catalog.current().map(|entry| entry.path().to_owned()));
        let arranged = self.stacks_arrange(&visible);
        let order = arranged.as_ref().map_or(&visible, |arranged| &arranged.order);
        let mut result = match self.catalog.apply_view(order) {
            ViewOutcome::Applied { .. } => {
                self.library.no_match = relaxed;
                self.stacks_adopt(arranged, current);
                self.features.stacks.filtered = Some(visible);
                let mut result = self.present_changed_view();
                if relaxed {
                    result.merge(self.show_filter_dropped());
                }
                result
            }
            ViewOutcome::Dropped => {
                self.features.stacks.forget_filter();
                self.library.view = None;
                self.library.no_match = true;
                let mut result = self.present_changed_view();
                result.merge(self.show_filter_dropped());
                result
            }
        };
        if let Some(status) = status {
            self.event_status = status;
            result.main.insert(MainProperty::StatusText);
        }
        self.note_library_values(&mut result);
        result
    }

    /// A removal left no visible photo and the catalog showed them all again: drop the request and what waited for the
    /// old view, and say so. Must run before the turn of the action that removed it is released.
    pub(super) fn settle_dropped_view(&mut self) -> ChangeSet {
        if !self.catalog.take_view_dropped() {
            return ChangeSet::default();
        }
        // Rust-only: the place switch may have hidden photos the view still matches.
        let hidden_by_place = self.places_filter_on()
            && self
                .features
                .stacks
                .filtered
                .as_ref()
                .is_some_and(|shown| shown.iter().any(|path| self.catalog.index_of(path) >= 0));
        self.features.stacks.forget_filter();
        // Only stacks folded the list: there is no filter to report as dropped.
        if self.library.view.is_none() {
            return ChangeSet {
                catalog_changed: true,
                ..ChangeSet::default()
            };
        }
        // A request that still waits is not the view that ran empty: it stays.
        let waiting = self.is_library_view_pending();
        let discarded = self.discard_waiting_commands();
        let title = self.update_folder_title(None);
        let mut result = ChangeSet {
            catalog_changed: true,
            ..ChangeSet::default()
        };
        result.merge(title);
        if !waiting && hidden_by_place {
            // The view did not run empty: it is applied again, and the switch then turns itself off.
            if let Some(request) = self.library.view.as_mut() {
                request.applied = false;
                request.keep_status = true;
            }
            if discarded {
                result.merge(self.show_action_not_run());
            }
        } else if !waiting {
            let request = self.library.view.take();
            // An action removes the photo before its file work: if that fails, the view comes back.
            if self.file_action_gate.is_held() {
                let gone = self.catalog.dropped_paths().to_vec();
                self.library.dropped = request.map(|request| (gone, request));
            }
            self.library.no_match = true;
            result.merge(self.show_filter_dropped());
        } else if discarded {
            result.merge(self.show_action_not_run());
        }
        self.note_library_values(&mut result);
        result
    }

    /// Re-reads the sidecar values a finished write made doubtful, if the view uses them or keywords go with them.
    pub(super) fn forget_noted_change(&mut self, photo: &str, change: &XmpChange) {
        self.forget_noted_changes(&[(photo.to_owned(), change.clone())]);
    }

    /// [`forget_noted_change`](Self::forget_noted_change) for many photos, in one pass over the folder.
    pub(super) fn forget_noted_changes(&mut self, changes: &[(String, XmpChange)]) {
        if changes.is_empty() {
            return;
        }
        let Some(index) = self.library.index.as_mut() else {
            return;
        };
        // Words that are forgotten and not read again are missing from the folder's words.
        let words = changes
            .iter()
            .any(|(photo, change)| matches!(change, XmpChange::Keywords(_)) || has_keywords(index, photo));
        index.forget_changes(changes);
        let view = self
            .library
            .view
            .as_ref()
            .map(ViewRequest::needs)
            .filter(|needs| needs.xmp);
        let Some(needs) = view.or_else(|| words.then_some(Needs { exif: false, xmp: true })) else {
            return;
        };
        let keys: std::collections::HashSet<String> = changes.iter().map(|(photo, _)| metadata_key(photo)).collect();
        let catalog = &self.catalog;
        index.request(
            (0..catalog.count())
                .map(|at| catalog.path_at(at))
                .chain(catalog.hidden_entries().iter().map(CatalogEntry::path))
                .filter(|path| keys.contains(&metadata_key(path))),
            needs,
        );
    }

    /// Ends the file commands and keys that wait (not the action that already runs). True when there was one.
    fn discard_waiting_commands(&mut self) -> bool {
        let discarded = !self.queued_file_commands.is_empty() || !self.deferred.is_empty();
        self.deferred.clear();
        if matches!(self.after_writes, Some(AfterWrites::FileTurn { .. })) {
            self.after_writes = None;
        }
        // A command whose turn has not arrived finishes it on arrival, having no record left.
        for (_, record) in std::mem::take(&mut self.queued_file_commands) {
            if let Some(turn) = record.turn {
                turn.finish();
            }
        }
        discarded
    }

    /// The visible photos or their order changed: preload and present the current one anew.
    pub(super) fn present_changed_view(&mut self) -> ChangeSet {
        if let Some(preload) = &self.preload_controller {
            preload.cancel();
        }
        self.clock.next_interaction();
        self.event_status = EventStatus::default();
        let format = Arc::clone(&self.format);
        let mut result = ChangeSet {
            catalog_changed: true,
            ..ChangeSet::default()
        };
        format.with_context(&mut |ctx| result.compare = self.presenter.compare_mut().clear(ctx));
        if self.catalog.current_index() >= 0 {
            result.merge(self.present_request(PresentRequest::new(self.catalog.current_index())));
        }
        result.merge(self.notify_navigation_state_changed());
        // Rust-only: the title says when only a part of the folder is shown.
        result.merge(self.update_folder_title(None));
        result
    }

    /// Rust-only: "Showing 34/500 (name)" while a filter, a collection or a saved filter hides photos; a sort alone
    /// hides none. Counts the photos a collapsed stack folds away as shown, as the menu does.
    pub(super) fn filter_title_suffix(&self) -> Option<String> {
        if !self.catalog.view_active() {
            return None;
        }
        let asked = self.library.view.as_ref()?;
        // While a newer request waits, the one before it is still on screen.
        let request = if asked.applied {
            asked
        } else {
            asked.previous.as_deref()?
        };
        if request.filter.is_empty() && request.collection.is_none() && request.search.is_none() {
            return None;
        }
        let total = self.catalog.count() + self.catalog.hidden_entries().len();
        let shown = self
            .catalog
            .stack_groups()
            .iter()
            .fold(self.catalog.count(), |shown, group| shown + group.others.len());
        let code = self.language_code();
        let text = text_for(&code, FeatureText::Shown { shown, total });
        let name = match (&request.collection, &request.search) {
            (Some(collection), _) => Some(display_name(collection, &code)),
            (None, Some(search)) => Some(shorten(&search.name)),
            (None, None) => None,
        };
        Some(match name {
            Some(name) => format!("{text} ({name})"),
            None => text,
        })
    }

    fn show_filter_dropped(&mut self) -> ChangeSet {
        let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::FilterDropped));
        self.set_status_text(&text)
    }
}
