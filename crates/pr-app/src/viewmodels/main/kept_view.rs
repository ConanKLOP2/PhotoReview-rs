//! Rust-only, no C# counterpart: "Keep sort and filter for every folder". Off by default. What the user chooses in
//! the "Filter and sort" entries while it is on is remembered, and asked for again when another folder opens. Off in
//! Basic mode.

use std::sync::Arc;

use pr_core::library::json_store::StoreError;
use pr_core::library::kept_view::{KeptView, KeptViewStore};
use pr_core::library::view::{Filter, SortSpec};

use super::state::{ChangeSet, MainViewModel};
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::find_texts;

#[derive(Debug, Default)]
pub(super) struct KeptViewState {
    store: Option<Arc<KeptViewStore>>,
    view: KeptView,
    /// The photo a path was opened by, until its load starts: a refused or forwarded open never gets there.
    pub(super) named_photo: Option<String>,
    /// The folder being loaded was asked for by one photo: it is not filtered away.
    pub(super) opened_by_name: bool,
    /// The photos of a new folder wait for values: say so once it is presented.
    announce: bool,
}

impl MainViewModel {
    /// Connects the stored choice and reads it. Once, before the first key.
    pub fn set_kept_view_store(&mut self, store: Arc<KeptViewStore>) {
        match store.load() {
            Ok(view) => self.features.kept_view.view = view,
            Err(error) => self
                .log
                .error(&format!("The kept sort and filter could not be read: {error}"), None),
        }
        self.features.kept_view.store = Some(store);
    }

    /// Whether the switch is on; `None` without a store (no menu entry).
    pub(super) fn keep_view_switch(&self) -> Option<bool> {
        self.features.kept_view.store.as_ref()?;
        Some(self.features.kept_view.view.on)
    }

    /// The menu switch. Turning it on keeps the view of now.
    pub(super) fn toggle_keep_view(&mut self) -> ChangeSet {
        let current = self.library_view().map(|(filter, sort)| (filter.clone(), sort));
        let view = &mut self.features.kept_view.view;
        view.on = !view.on;
        if view.on {
            let (filter, sort) = current.unwrap_or_default();
            view.remember(&filter, sort);
        }
        self.save_kept_view();
        let mut result = ChangeSet::default();
        self.note_library_values(&mut result);
        result
    }

    /// The user changed the shown filter from `shown` to `filter`, or chose `sort` (`None`: no sort was chosen).
    /// What the choice did not touch stays as kept: the shown view can lack it (a photo opened by name, a kept view
    /// that matched nothing, a saved filter).
    pub(super) fn remember_view(&mut self, shown: &Filter, filter: &Filter, sort: Option<Option<SortSpec>>) {
        let view = &mut self.features.kept_view.view;
        if !view.on {
            return;
        }
        if shown.ratings != filter.ratings {
            view.filter.ratings.clone_from(&filter.ratings);
        }
        if shown.flags != filter.flags {
            view.filter.flags.clone_from(&filter.flags);
        }
        if shown.labels != filter.labels {
            view.filter.labels.clone_from(&filter.labels);
        }
        if let Some(sort) = sort {
            view.sort = sort;
        }
        self.save_kept_view();
    }

    /// The user cleared the view: nothing is kept but the switch.
    pub(super) fn forget_kept_view(&mut self) {
        if !self.features.kept_view.view.on {
            return;
        }
        self.features.kept_view.view.remember(&Filter::default(), None);
        self.save_kept_view();
    }

    fn save_kept_view(&self) {
        let Some(store) = self.features.kept_view.store.clone() else {
            return;
        };
        let view = self.features.kept_view.view.clone();
        let log = Arc::clone(&self.log);
        self.runner.run(
            "kept-view",
            Box::new(move || {
                let saved: Result<(), StoreError> = catch_job(
                    || store.save(&view),
                    |text| Err(StoreError::Io(std::io::Error::other(text))),
                );
                if let Err(error) = saved {
                    log.error(&format!("The kept sort and filter were not saved: {error}"), None);
                }
            }),
        );
    }

    /// The photos of a folder just arrived: ask for the kept view. Applied once the load is over.
    pub(super) fn apply_kept_view(&mut self) {
        let by_name = std::mem::take(&mut self.features.kept_view.opened_by_name);
        if self.basic_mode() || !self.features.kept_view.view.on {
            return;
        }
        let view = &self.features.kept_view.view;
        let filter = if by_name {
            Filter::default()
        } else {
            view.filter.clone()
        };
        let sort = view.sort;
        self.features.kept_view.announce = self.queue_kept_view(filter, sort);
    }

    /// The status line while a new folder waits for the kept view.
    pub(super) fn announce_kept_view(&mut self) -> ChangeSet {
        if !std::mem::take(&mut self.features.kept_view.announce) || !self.is_library_view_pending() {
            return ChangeSet::default();
        }
        let text = find_texts::reading_for_kept_view(&self.language_code());
        self.set_status_text(&text)
    }
}
