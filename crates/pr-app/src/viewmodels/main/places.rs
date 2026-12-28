//! Rust-only, no C# counterpart: places from GPS. Its state, events and hooks; `features` calls them.

use super::state::{ChangeSet, MainViewModel};
use crate::input::feature_keys::FeatureKey;
use crate::menus::model::MenuItemModel;

#[derive(Debug, Default)]
pub(super) struct PlacesState {}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum PlacesEvent {}

impl MainViewModel {
    /// Whether the place filter keeps `path`; no place filter exists yet.
    pub(super) fn passes_place_filter(&self, _path: &str) -> bool {
        true
    }

    pub(super) fn places_idle(&self) -> bool {
        true
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn places_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `places_heavy` stays true until it has cleaned up.
    pub(super) fn places_stop_job(&self) {}

    pub(super) fn places_menu(&self) -> Vec<MenuItemModel> {
        Vec::new()
    }

    pub(super) fn places_action(&mut self, _id: &str) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn places_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn places_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn places_event(&mut self, event: PlacesEvent) -> ChangeSet {
        match event {}
    }

    pub(super) fn places_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn places_source_left(&mut self) {}

    pub(super) fn places_close(&mut self) {}

    /// Esc: true when this call stopped something.
    pub(super) fn places_cancel(&mut self) -> bool {
        false
    }
}
