//! Rust-only (no C# counterpart): the Versions panel of Develop: "Save as version" and one row for each stored version
//! of the edits, with apply (the name), replace, rename and delete; below them the undo of the last delete.

use pr_core::edit::versions::Version;

use crate::input::primitives::RectD;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::menus::library::shorten;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions, VersionCommand, VersionsView};
use crate::workspace::builder::{GAP, PanelBuilder, ROW, hashed_index};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

/// Each version has [`PARTS`] item indexes, from a number made of the photo and its id.
const PARTS: u32 = 4;
const APPLY: u32 = 0;
const REPLACE: u32 = 1;
const RENAME: u32 = 2;
const DELETE: u32 = 3;
/// The versions use the indexes below this number.
const FIXED: u32 = 1 << 30;
const SAVE: u32 = FIXED;
const UNDO: u32 = FIXED + 1;
const UNREAD: u32 = FIXED + 2;
/// Side of the small buttons, DIP.
const BUTTON: f64 = 22.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` outside Develop, without a store and while the recipe is read.
    pub view: Option<VersionsView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub photo: String,
    pub folder_epoch: i64,
    pub command: VersionCommand,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    Snapshot {
        view: vm.versions_view(),
    }
}

pub fn want(vm: &mut MainViewModel, visible: bool) -> ChangeSet {
    vm.want_versions(visible)
}

/// The item index of the first part of `version`: a press on a row is never released as another one.
fn first_index(photo: &str, version: &Version) -> u32 {
    hashed_index(&format!("{photo}\n{}", version.id), FIXED / PARTS) * PARTS
}

fn button(text: &str) -> ItemKind {
    ItemKind::Button {
        text: text.to_owned(),
        active: false,
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(view) = &snapshot.view else {
        return;
    };
    out.section(out.text(WorkspaceText::PanelVersions));
    let row = out.row(ROW);
    let text = out.text(WorkspaceText::SaveVersion);
    out.push(SAVE, row, button(&text), true);
    if view.unreadable {
        let text = out.text(WorkspaceText::VersionsNotRead);
        out.label(UNREAD, text);
    }
    for version in &view.versions {
        let first = first_index(&view.photo, version);
        let row = out.row(ROW);
        let name = RectD {
            width: (row.width - 3.0 * (BUTTON + GAP)).max(0.0),
            ..row
        };
        out.push(first + APPLY, name, button(&shorten(&version.name)), version.readable);
        let tip = if version.readable {
            workspace_texts::apply_version(out.language(), &version.name)
        } else {
            out.text(WorkspaceText::VersionUnreadable)
        };
        out.tooltip(first + APPLY, tip);
        for (part, place, glyph, tip, enabled) in [
            (
                REPLACE,
                3.0,
                "\u{21BB}",
                WorkspaceText::ReplaceVersion,
                version.readable,
            ),
            (RENAME, 2.0, "\u{270E}", WorkspaceText::RenameVersion, true),
            (DELETE, 1.0, "\u{2715}", WorkspaceText::DeleteVersion, true),
        ] {
            let rect = RectD {
                x: row.right() - place * BUTTON - (place - 1.0) * GAP,
                width: BUTTON,
                ..row
            };
            out.push(first + part, rect, button(glyph), enabled);
            out.tooltip(first + part, out.text(tip));
        }
    }
    if let Some(name) = &view.restorable {
        let row = out.row(ROW);
        let text = workspace_texts::undo_delete_version(out.language(), name);
        out.push(UNDO, row, button(&shorten(&text)), true);
        out.tooltip(UNDO, text);
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let view = snapshot.view.as_ref()?;
    let command = match id.index {
        SAVE => VersionCommand::Save,
        UNDO => VersionCommand::UndoDelete,
        index => {
            let version = view
                .versions
                .iter()
                .find(|version| first_index(&view.photo, version) == index - index % PARTS)?;
            match index % PARTS {
                APPLY => VersionCommand::Apply(version.id),
                REPLACE => VersionCommand::Replace(version.id),
                RENAME => VersionCommand::Rename(version.id),
                _ => VersionCommand::Delete(version.id),
            }
        }
    };
    Some(Action {
        photo: view.photo.clone(),
        folder_epoch: view.folder_epoch,
        command,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    vm.apply_version_command(&action.photo, action.folder_epoch, action.command)
}
