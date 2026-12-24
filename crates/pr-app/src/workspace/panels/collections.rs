//! Rust-only (no C# counterpart): the Quick Collection and the collections (step W9).

use crate::input::primitives::RectD;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot;

#[derive(Debug, Clone, PartialEq)]
pub struct Action;

pub fn key(revisions: &Revisions) -> Option<Revisions> {
    Some(Revisions {
        folder: revisions.folder,
        list: revisions.list,
        collections: revisions.collections,
        language: revisions.language,
        ..Revisions::default()
    })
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
