//! Rust-only (no C# counterpart): the Export button at the foot of the left panel (step W9). The size and quality are
//! those chosen in the right-click menu.

use crate::input::primitives::RectD;
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::rating::Target;
use crate::workspace::scene::ItemKind;

const EXPORT: u32 = 0;
const HEIGHT: f64 = 28.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// The photo Export takes; `None` without an exporter or a photo.
    pub target: Option<Target>,
    pub running: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action(pub Target);

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some(state) = vm.export_menu_state() else {
        return Snapshot::default();
    };
    let folder_epoch = vm.folder_load_epoch();
    Snapshot {
        target: vm.export_source().map(|photo| Target { photo, folder_epoch }),
        running: state.running,
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    if snapshot.target.is_none() {
        return;
    }
    let row = out.row(HEIGHT);
    let kind = ItemKind::Button {
        text: out.text(WorkspaceText::Export),
        active: false,
    };
    out.push(EXPORT, row, kind, !snapshot.running);
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    (id.index == EXPORT)
        .then(|| snapshot.target.clone().map(Action))
        .flatten()
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    vm.export_photo(&action.0.photo, action.0.folder_epoch)
}
