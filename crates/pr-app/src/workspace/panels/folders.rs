//! Rust-only (no C# counterpart): the current folder among its siblings (step W12).

use crate::input::primitives::RectD;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::{PanelKind, ShellSnapshot};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot;

#[derive(Debug, Clone, PartialEq)]
pub struct Action;

pub fn key(revisions: &Revisions) -> Option<Revisions> {
    let mut result = Revisions {
        folder: revisions.folder,
        language: revisions.language,
        ..Revisions::default()
    };
    // Its own worker only: new data of another panel does not read the folders again.
    let own = PanelKind::Folders as usize;
    result.panels[own] = revisions.panels[own];
    Some(result)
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

/// What the view model keeps for the panel (step W12).
#[derive(Debug, Default)]
pub struct State;

/// A worker's answer (step W12).
#[derive(Debug)]
pub struct Event;

pub fn want(_vm: &mut MainViewModel, _visible: bool) -> ChangeSet {
    ChangeSet::default()
}

pub fn handle_event(_vm: &mut MainViewModel, _event: Event) -> ChangeSet {
    ChangeSet::default()
}
