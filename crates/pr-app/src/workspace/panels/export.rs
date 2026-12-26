//! Rust-only (no C# counterpart): the Export buttons at the foot of the left panel (step W9). "Export" takes the options
//! remembered; "Export options…" shows them first.

use crate::input::primitives::RectD;
use crate::localization::export_texts;
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::rating::Target;
use crate::workspace::scene::ItemKind;

const EXPORT: u32 = 0;
const OPTIONS: u32 = 1;
const HEIGHT: f64 = 28.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// The photo Export takes; `None` without an exporter or a photo.
    pub target: Option<Target>,
    pub running: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    /// Show the options dialog first.
    pub options: bool,
}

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
    let row = out.row(HEIGHT);
    let kind = ItemKind::Button {
        text: export_texts::options_button(out.language()),
        active: false,
    };
    out.push(OPTIONS, row, kind, !snapshot.running);
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let options = match id.index {
        EXPORT => false,
        OPTIONS => true,
        _ => return None,
    };
    let target = snapshot.target.clone()?;
    Some(Action { target, options })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    let Target { photo, folder_epoch } = &action.target;
    if action.options {
        vm.export_photo_with_options(photo, *folder_epoch)
    } else {
        vm.export_photo(photo, *folder_epoch)
    }
}
