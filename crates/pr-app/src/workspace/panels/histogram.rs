//! Rust-only (no C# counterpart): the histogram of the image on screen (step W13).

use crate::input::primitives::RectD;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot;

#[derive(Debug, Clone, PartialEq)]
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

/// What the view model keeps for the panel (step W13).
#[derive(Debug, Default)]
pub struct State;

/// A worker's answer (step W13).
#[derive(Debug)]
pub struct Event;

pub fn want(_vm: &mut MainViewModel, _visible: bool) -> ChangeSet {
    ChangeSet::default()
}

pub fn handle_event(_vm: &mut MainViewModel, _event: Event) -> ChangeSet {
    ChangeSet::default()
}
