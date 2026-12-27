//! Rust-only, no C# counterpart: the slideshow. Its state, events and hooks; `features` calls them.

use super::state::{ChangeSet, MainViewModel};
use crate::input::feature_keys::FeatureKey;
use crate::menus::model::MenuItemModel;

#[derive(Debug, Default)]
pub(super) struct SlideshowState {}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum SlideshowEvent {}

impl MainViewModel {
    pub(super) fn slideshow_idle(&self) -> bool {
        true
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn slideshow_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `slideshow_heavy` stays true until it has cleaned up.
    pub(super) fn slideshow_stop_job(&self) {}

    pub(super) fn slideshow_menu(&self) -> Vec<MenuItemModel> {
        Vec::new()
    }

    pub(super) fn slideshow_action(&mut self, _id: &str) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn slideshow_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn slideshow_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn slideshow_event(&mut self, event: SlideshowEvent) -> ChangeSet {
        match event {}
    }

    pub(super) fn slideshow_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn slideshow_source_left(&mut self) {}

    pub(super) fn slideshow_close(&mut self) {}

    /// Esc: true when this call stopped something.
    pub(super) fn slideshow_cancel(&mut self) -> bool {
        false
    }
}
