//! Rust-only (no C# counterpart): the Versions panel of Develop: "Save as version" and one row for each stored version
//! of the edits, with apply (the name), export, replace, rename and delete; above them "Export all versions" and "Export
//! options…", which shows the options before all of them are exported; below them the undo of the last delete. Without an exporter there are no export buttons.

use pr_core::edit::versions::Version;

use crate::input::primitives::RectD;
use crate::localization::export_texts;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::menus::library::shorten;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions, VersionCommand, VersionsView};
use crate::workspace::builder::{GAP, PanelBuilder, ROW, hashed_index};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

/// Each version has [`PARTS`] item indexes, from a number made of the photo and its id.
const PARTS: u32 = 8;
const APPLY: u32 = 0;
const REPLACE: u32 = 1;
const RENAME: u32 = 2;
const DELETE: u32 = 3;
const EXPORT: u32 = 4;
/// The versions use the indexes below this number.
const FIXED: u32 = 1 << 30;
const SAVE: u32 = FIXED;
const UNDO: u32 = FIXED + 1;
const UNREAD: u32 = FIXED + 2;
const EXPORT_ALL: u32 = FIXED + 3;
const EXPORT_OPTIONS: u32 = FIXED + 4;
/// Side of the small buttons, DIP.
const BUTTON: f64 = 22.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` outside Develop, without a store and while the recipe is read.
    pub view: Option<VersionsView>,
    /// Whether the export buttons take a click; `None`: they are not shown.
    pub export: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub photo: String,
    pub folder_epoch: i64,
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Version(VersionCommand),
    /// Exports one stored version.
    Export(u64),
    ExportAll,
    /// The options dialog, for all versions.
    ExportOptions,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    Snapshot {
        view: vm.versions_view(),
        export: vm.version_export_ready(),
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
    if let Some(ready) = snapshot.export {
        let row = out.row(ROW);
        let text = out.text(WorkspaceText::ExportAllVersions);
        out.push(EXPORT_ALL, row, button(&text), ready);
        // A row of its own: two such texts do not fit side by side in a narrow panel.
        let row = out.row(ROW);
        let text = export_texts::options_button(out.language());
        out.push(EXPORT_OPTIONS, row, button(&text), ready);
    }
    if view.unreadable {
        let text = out.text(WorkspaceText::VersionsNotRead);
        out.label(UNREAD, text);
    }
    for version in &view.versions {
        let first = first_index(&view.photo, version);
        let row = out.row(ROW);
        let buttons = if snapshot.export.is_some() { 4.0 } else { 3.0 };
        let name = RectD {
            width: (row.width - buttons * (BUTTON + GAP)).max(0.0),
            ..row
        };
        out.push(first + APPLY, name, button(&shorten(&version.name)), version.readable);
        let tip = if version.readable {
            workspace_texts::apply_version(out.language(), &version.name)
        } else {
            out.text(WorkspaceText::VersionUnreadable)
        };
        out.tooltip(first + APPLY, tip);
        let export = snapshot.export.map(|ready| {
            (
                EXPORT,
                4.0,
                "\u{2193}",
                WorkspaceText::ExportVersion,
                ready && version.readable,
            )
        });
        for (part, place, glyph, tip, enabled) in export.into_iter().chain([
            (
                REPLACE,
                3.0,
                "\u{21BB}",
                WorkspaceText::ReplaceVersion,
                version.readable,
            ),
            (RENAME, 2.0, "\u{270E}", WorkspaceText::RenameVersion, true),
            (DELETE, 1.0, "\u{2715}", WorkspaceText::DeleteVersion, true),
        ]) {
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
        SAVE => Command::Version(VersionCommand::Save),
        UNDO => Command::Version(VersionCommand::UndoDelete),
        EXPORT_ALL => Command::ExportAll,
        EXPORT_OPTIONS => Command::ExportOptions,
        index => {
            let version = view
                .versions
                .iter()
                .find(|version| first_index(&view.photo, version) == index - index % PARTS)?;
            match index % PARTS {
                APPLY => Command::Version(VersionCommand::Apply(version.id)),
                REPLACE => Command::Version(VersionCommand::Replace(version.id)),
                RENAME => Command::Version(VersionCommand::Rename(version.id)),
                DELETE => Command::Version(VersionCommand::Delete(version.id)),
                EXPORT => Command::Export(version.id),
                _ => return None,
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
    let (photo, folder_epoch) = (&action.photo, action.folder_epoch);
    match action.command {
        Command::Version(command) => vm.apply_version_command(photo, folder_epoch, command),
        Command::Export(id) => vm.export_version(photo, folder_epoch, id),
        Command::ExportAll => vm.export_all_versions(photo, folder_epoch),
        Command::ExportOptions => vm.export_versions_with_options(photo, folder_epoch),
    }
}
