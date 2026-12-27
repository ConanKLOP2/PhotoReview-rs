//! Rust-only, no C# counterpart: stacks of photos. Its state, events and hooks; `features` calls them.

use super::state::{ChangeSet, MainViewModel};
use super::thumbnails::StackBadge;
use crate::input::feature_keys::FeatureKey;
use crate::menus::model::MenuItemModel;

#[derive(Debug, Default)]
pub(super) struct StacksState {}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum StacksEvent {}

impl MainViewModel {
    pub(super) fn stacks_idle(&self) -> bool {
        true
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn stacks_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `stacks_heavy` stays true until it has cleaned up.
    pub(super) fn stacks_stop_job(&self) {}

    pub(super) fn stacks_menu(&self) -> Vec<MenuItemModel> {
        Vec::new()
    }

    pub(super) fn stacks_action(&mut self, _id: &str) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn stacks_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn stacks_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn stacks_event(&mut self, event: StacksEvent) -> ChangeSet {
        match event {}
    }

    pub(super) fn stacks_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn stacks_source_left(&mut self) {}

    pub(super) fn stacks_close(&mut self) {}

    /// Esc: true when this call stopped something.
    pub(super) fn stacks_cancel(&mut self) -> bool {
        false
    }

    /// The stack part of the badge of the cell of `path`; `None` while there is nothing to show.
    pub(super) fn stack_badge(&self, _path: &str) -> Option<StackBadge> {
        None
    }
}
