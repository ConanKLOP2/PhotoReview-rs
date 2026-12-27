//! Rust-only (no C# counterpart): the "People" panel, for the people in the photos. It has no content yet, so it adds no items and no header.

use crate::input::primitives::RectD;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action;

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(_vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    Snapshot
}

pub fn build(_snapshot: &Snapshot, _out: &mut PanelBuilder<'_>) {}

pub fn action(_outcome: &Outcome, _item: Option<RectD>, _snapshot: &Snapshot) -> Option<Action> {
    None
}

pub fn apply(_vm: &mut MainViewModel, _action: &Action) -> ChangeSet {
    ChangeSet::default()
}
