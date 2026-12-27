//! Rust-only, no C# counterpart: import from a card or a device. Its state, events and hooks; `features` calls them.

use super::state::{ChangeSet, MainViewModel};
use crate::input::feature_keys::FeatureKey;
use crate::menus::model::MenuItemModel;

#[derive(Debug, Default)]
pub(super) struct ImportState {}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum ImportEvent {}

impl MainViewModel {
    pub(super) fn import_idle(&self) -> bool {
        true
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn import_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `import_heavy` stays true until it has cleaned up.
    pub(super) fn import_stop_job(&self) {}

    pub(super) fn import_menu(&self) -> Vec<MenuItemModel> {
        Vec::new()
    }

    pub(super) fn import_action(&mut self, _id: &str) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn import_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn import_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn import_event(&mut self, event: ImportEvent) -> ChangeSet {
        match event {}
    }

    pub(super) fn import_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn import_source_left(&mut self) {}

    pub(super) fn import_close(&mut self) {}

    /// Esc: true when this call stopped something.
    pub(super) fn import_cancel(&mut self) -> bool {
        false
    }
}
