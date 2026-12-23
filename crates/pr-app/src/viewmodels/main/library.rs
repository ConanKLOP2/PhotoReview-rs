//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, L5): applying and clearing the filtered or sorted view of
//! the open folder, and the metadata index it reads from.
//!
//! - A requested view is applied once, when the index has every value it needs and no folder load, Explorer order or
//!   file action is running. A photo re-rated out of it stays until it is applied again.
//! - Opening or reloading a folder drops the request and the values read; nothing is saved between sessions.
//! - File commands and held keys that waited when the view was cleared or dropped are discarded: they were meant for
//!   the photo of the old view.

use std::collections::HashMap;
use std::sync::Arc;

use pr_core::catalog::view_state::ViewOutcome;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::meta::PhotoMeta;
use pr_core::library::view::{Filter, SortKey, SortSpec, plan_view};
use pr_core::metadata::{LabelNames, XmpChange, metadata_key};

use super::rating::AfterWrites;
use super::state::{ChangeSet, EventStatus, MainEvent, MainViewModel};
use crate::coordinators::metadata_index::{IndexEvent, MetadataIndex, MetadataSource, Needs, PreloadGate};
use crate::coordinators::presenter::state::PresentRequest;
use crate::localization::feature_texts::{FeatureText, text_for};

#[derive(Debug)]
struct ViewRequest {
    filter: Filter,
    sort: Option<SortSpec>,
    applied: bool,
}

impl ViewRequest {
    fn needs(&self) -> Needs {
        let sort = self.sort.map(|sort| sort.key);
        Needs {
            exif: self.filter.needs_exif()
                || matches!(
                    sort,
                    Some(SortKey::CaptureDate | SortKey::Iso | SortKey::Camera | SortKey::Lens)
                ),
            xmp: self.filter.needs_xmp() || sort == Some(SortKey::Rating),
        }
    }
}

/// The view asked for and the index of one window.
#[derive(Default)]
pub(super) struct LibraryState {
    index: Option<MetadataIndex>,
    source: Option<Arc<dyn MetadataSource>>,
    /// Read at the first label key, the only change whose text depends on them.
    names: Option<LabelNames>,
    view: Option<ViewRequest>,
}

impl LibraryState {
    pub(super) fn index_busy(&self) -> bool {
        self.index.as_ref().is_some_and(MetadataIndex::is_busy)
    }

    /// Another folder (or a reload, or the window closing): drop the request and stop reading.
    pub(super) fn reset(&mut self) {
        self.view = None;
        if let Some(index) = self.index.as_mut() {
            index.reset();
        }
    }

    /// A rating, flag or label key was accepted for `photo`.
    pub(super) fn note_change(&mut self, photo: &str, change: &XmpChange) {
        let (Some(index), Some(source)) = (self.index.as_mut(), self.source.as_ref()) else {
            return;
        };
        let none = LabelNames::default();
        let names = if matches!(change, XmpChange::Label(Some(_))) {
            self.names.get_or_insert_with(|| source.label_names())
        } else {
            &none
        };
        index.note_change(photo, change, names);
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
            Arc::clone(&source),
            gate,
            Arc::clone(&self.runner),
            move |event| inbox.send(MainEvent::Index(event)),
        ));
        self.library.source = Some(source);
    }

    /// The filter and sort that are applied or still waiting to be.
    pub fn library_view(&self) -> Option<(&Filter, Option<SortSpec>)> {
        self.library
            .view
            .as_ref()
            .filter(|request| !request.applied || self.catalog.view_active())
            .map(|request| (&request.filter, request.sort))
    }

    /// True while a requested view waits for the index, a folder load or a file action.
    pub fn is_library_view_pending(&self) -> bool {
        self.library.view.as_ref().is_some_and(|request| !request.applied)
    }

    /// Show the photos that match `filter`, in `sort` order (`None`: folder order). Applied at once when everything it
    /// needs is known and nothing runs, else later. An empty filter without a sort is [`Self::clear_library_view`].
    pub fn apply_library_view(&mut self, filter: Filter, sort: Option<SortSpec>) -> ChangeSet {
        if filter.is_empty() && sort.is_none() {
            return self.clear_library_view();
        }
        if self.library.index.is_none() {
            return ChangeSet::default();
        }
        self.library.view = Some(ViewRequest {
            filter,
            sort,
            applied: false,
        });
        self.request_view_values();
        self.try_apply_view()
    }

    /// Show every photo again in folder order; the photo on screen stays. What was read stays known.
    pub fn clear_library_view(&mut self) -> ChangeSet {
        self.library.view = None;
        if !self.catalog.clear_view() {
            return ChangeSet::default();
        }
        let discarded = self.discard_waiting_commands();
        let mut result = self.present_changed_view();
        if discarded {
            result.merge(self.show_action_not_run());
        }
        result
    }

    /// Asks the index for what the view needs of every photo, shown or hidden. Known values are not read again.
    fn request_view_values(&mut self) {
        let (Some(index), Some(request)) = (self.library.index.as_mut(), self.library.view.as_ref()) else {
            return;
        };
        let entries = self.catalog.base_entries();
        index.request(
            entries.iter().map(pr_core::catalog::types::CatalogEntry::path),
            request.needs(),
        );
    }

    /// The index reported one photo.
    pub(super) fn handle_index_event(&mut self, event: IndexEvent) -> ChangeSet {
        if let Some(index) = self.library.index.as_mut() {
            index.complete(event);
        }
        self.try_apply_view()
    }

    /// Applies the waiting view if it can be applied now.
    pub(super) fn try_apply_view(&mut self) -> ChangeSet {
        if !self.is_library_view_pending()
            || self.is_closed
            || self.pending_open.is_some()
            || self.folder_coordinator.pending_order()
            || self.file_action_gate.is_held()
            || !self.queued_file_commands.is_empty()
            || !self.deferred.is_empty()
            || self.library.index_busy()
            || self.catalog.count() == 0
        {
            return ChangeSet::default();
        }
        // Photos that came or were renamed since the request are not known yet.
        self.request_view_values();
        if self.library.index_busy() {
            return ChangeSet::default();
        }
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
        let visible: Vec<String> = plan.visible.iter().map(|&at| entries[at].path().to_owned()).collect();
        request.applied = true;
        match self.catalog.apply_view(&visible) {
            ViewOutcome::Applied { .. } => self.present_changed_view(),
            ViewOutcome::Dropped => {
                self.library.view = None;
                let mut result = self.present_changed_view();
                result.merge(self.show_filter_dropped());
                result
            }
        }
    }

    /// A removal left no visible photo and the catalog showed them all again: drop the request and what waited for the
    /// old view, and say so. Must run before the turn of the action that removed it is released.
    pub(super) fn settle_dropped_view(&mut self) -> ChangeSet {
        if !self.catalog.take_view_dropped() {
            return ChangeSet::default();
        }
        self.library.view = None;
        self.discard_waiting_commands();
        let mut result = ChangeSet {
            catalog_changed: true,
            ..ChangeSet::default()
        };
        result.merge(self.show_filter_dropped());
        result
    }

    /// Re-reads the sidecar values a failed write made doubtful, if the view uses them.
    pub(super) fn forget_failed_change(&mut self, photo: &str, change: &XmpChange) {
        let Some(index) = self.library.index.as_mut() else {
            return;
        };
        index.forget_change(photo, change);
        let Some(needs) = self
            .library
            .view
            .as_ref()
            .map(ViewRequest::needs)
            .filter(|needs| needs.xmp)
        else {
            return;
        };
        let key = metadata_key(photo);
        let entries = self.catalog.base_entries();
        index.request(
            entries
                .iter()
                .map(pr_core::catalog::types::CatalogEntry::path)
                .filter(|path| metadata_key(path) == key),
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
    fn present_changed_view(&mut self) -> ChangeSet {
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
        result
    }

    fn show_filter_dropped(&mut self) -> ChangeSet {
        let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::FilterDropped));
        self.set_status_text(&text)
    }
}
