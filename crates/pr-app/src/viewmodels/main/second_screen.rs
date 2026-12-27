//! Rust-only, no C# counterpart: the second window on another screen. Its state, events and hooks; `features` calls them.

use super::state::{ChangeSet, MainViewModel};
use crate::input::feature_keys::FeatureKey;
use crate::menus::model::MenuItemModel;

#[derive(Debug, Default)]
pub(super) struct SecondScreenState {}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum SecondScreenEvent {}

impl MainViewModel {
    pub(super) fn second_screen_idle(&self) -> bool {
        true
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn second_screen_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `second_screen_heavy` stays true until it has cleaned up.
    pub(super) fn second_screen_stop_job(&self) {}

    pub(super) fn second_screen_menu(&self) -> Vec<MenuItemModel> {
        Vec::new()
    }

    pub(super) fn second_screen_action(&mut self, _id: &str) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn second_screen_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn second_screen_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn second_screen_event(&mut self, event: SecondScreenEvent) -> ChangeSet {
        match event {}
    }

    pub(super) fn second_screen_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn second_screen_source_left(&mut self) {}

    pub(super) fn second_screen_close(&mut self) {}

    /// Esc: true when this call stopped something.
    pub(super) fn second_screen_cancel(&mut self) -> bool {
        false
    }
}
