//! Rust-only, no C# counterpart: stacks of photos. Its state, events and hooks; `features` calls them.

use std::sync::Arc;

use pr_core::library::stacks::StackStore;

use super::state::{ChangeSet, MainViewModel};
use super::thumbnails::StackBadge;
use crate::input::feature_keys::FeatureKey;
use crate::localization::stack_texts;
use crate::menus::model::MenuItemModel;

#[derive(Debug, Default)]
pub(super) struct StacksState {}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum StacksEvent {}

impl MainViewModel {
    /// Connect the stack store: its members follow moves, renames, their undo and a folder of the library found
    /// again. Once, before the first key. Nothing is read here.
    pub fn set_stack_store(&mut self, store: Arc<StackStore>) {
        self.file_action_controller.set_stack_store(Arc::clone(&store));
        self.roots.set_stacks(store);
    }

    /// Logs the stacks a file action could not take along; the last sentence is for the status line.
    pub(super) fn note_stack_follow_failures(&mut self) -> Option<String> {
        let mut last = None;
        for detail in self.file_action_controller.take_stack_failures() {
            let text = self.with_ctx(|ctx| stack_texts::not_followed(ctx.texts.code(), &detail));
            self.log.error(&text, None);
            if self.close_deferred.get() {
                self.close_failures.push(text.clone());
            }
            last = Some(text);
        }
        last
    }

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
