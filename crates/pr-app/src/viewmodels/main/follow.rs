//! Rust-only, no C# counterpart: following a folder that receives photos. Its state, events and hooks; `features` calls them.

use super::state::{ChangeSet, MainViewModel};
use crate::input::feature_keys::FeatureKey;
use crate::menus::model::MenuItemModel;

#[derive(Debug, Default)]
pub(super) struct FollowState {}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum FollowEvent {}

impl MainViewModel {
    pub(super) fn follow_idle(&self) -> bool {
        true
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn follow_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `follow_heavy` stays true until it has cleaned up.
    pub(super) fn follow_stop_job(&self) {}

    pub(super) fn follow_menu(&self) -> Vec<MenuItemModel> {
        Vec::new()
    }

    pub(super) fn follow_action(&mut self, _id: &str) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn follow_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn follow_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn follow_event(&mut self, event: FollowEvent) -> ChangeSet {
        match event {}
    }

    pub(super) fn follow_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn follow_source_left(&mut self) {}

    pub(super) fn follow_close(&mut self) {}

    /// Esc: true when this call stopped something.
    pub(super) fn follow_cancel(&mut self) -> bool {
        false
    }
}
