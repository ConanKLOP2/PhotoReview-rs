//! Rust-only, no C# counterpart: soft proofing. Its state, events and hooks; `features` calls them.

use super::state::{ChangeSet, MainViewModel};
use crate::input::feature_keys::FeatureKey;
use crate::menus::model::MenuItemModel;

#[derive(Debug, Default)]
pub(super) struct ProofState {}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum ProofEvent {}

impl MainViewModel {
    pub(super) fn proof_idle(&self) -> bool {
        true
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn proof_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `proof_heavy` stays true until it has cleaned up.
    pub(super) fn proof_stop_job(&self) {}

    pub(super) fn proof_menu(&self) -> Vec<MenuItemModel> {
        Vec::new()
    }

    pub(super) fn proof_action(&mut self, _id: &str) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn proof_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn proof_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn proof_event(&mut self, event: ProofEvent) -> ChangeSet {
        match event {}
    }

    pub(super) fn proof_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn proof_source_left(&mut self) {}

    pub(super) fn proof_close(&mut self) {}

    /// Esc: true when this call stopped something.
    pub(super) fn proof_cancel(&mut self) -> bool {
        false
    }
}
