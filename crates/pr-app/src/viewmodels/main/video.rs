//! Rust-only, no C# counterpart: videos. Its state, events and hooks; `features` calls them.

use super::state::{ChangeSet, MainViewModel};
use super::thumbnails::VideoBadge;
use crate::input::feature_keys::FeatureKey;
use crate::menus::model::MenuItemModel;

#[derive(Debug, Default)]
pub(super) struct VideoState {}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum VideoEvent {}

impl MainViewModel {
    pub(super) fn video_idle(&self) -> bool {
        true
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn video_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `video_heavy` stays true until it has cleaned up.
    pub(super) fn video_stop_job(&self) {}

    pub(super) fn video_menu(&self) -> Vec<MenuItemModel> {
        Vec::new()
    }

    pub(super) fn video_action(&mut self, _id: &str) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn video_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn video_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn video_event(&mut self, event: VideoEvent) -> ChangeSet {
        match event {}
    }

    pub(super) fn video_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn video_source_left(&mut self) {}

    pub(super) fn video_close(&mut self) {}

    /// Esc: true when this call stopped something.
    pub(super) fn video_cancel(&mut self) -> bool {
        false
    }

    /// The video part of the badge of the cell of `path`; `None` while there is nothing to show.
    pub(super) fn video_badge(&self, _path: &str) -> Option<VideoBadge> {
        None
    }
}
