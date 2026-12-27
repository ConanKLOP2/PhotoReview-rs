//! Rust-only, no C# counterpart: printing. Its state, events and hooks; `features` calls them.

use super::state::{ChangeSet, MainViewModel};
use crate::input::feature_keys::FeatureKey;
use crate::menus::model::MenuItemModel;

#[derive(Debug, Default)]
pub(super) struct PrintState {}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum PrintEvent {}

impl MainViewModel {
    pub(super) fn print_idle(&self) -> bool {
        true
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn print_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `print_heavy` stays true until it has cleaned up.
    pub(super) fn print_stop_job(&self) {}

    pub(super) fn print_menu(&self) -> Vec<MenuItemModel> {
        Vec::new()
    }

    pub(super) fn print_action(&mut self, _id: &str) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn print_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn print_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn print_event(&mut self, event: PrintEvent) -> ChangeSet {
        match event {}
    }

    pub(super) fn print_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn print_source_left(&mut self) {}

    pub(super) fn print_close(&mut self) {}

    /// Esc: true when this call stopped something.
    pub(super) fn print_cancel(&mut self) -> bool {
        false
    }
}
