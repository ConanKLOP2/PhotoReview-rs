//! Rust-only (no C# counterpart): the Quick Collection and the collections (step W9): one row each with the number of
//! photos of the folder in it; a click shows only those, a second one all again. Rename and delete are beside every
//! collection but the Quick Collection, "New collection" is below. Whether the photo on screen is in the Quick
//! Collection is in the rating panel: this one is not read again for another photo.

use pr_core::library::collections::QUICK_COLLECTION;
use pr_core::text::eq_ignore_case;

use crate::input::primitives::RectD;
use crate::localization::feature_texts::{self, FeatureText};
use crate::localization::workspace_texts::WorkspaceText;
use crate::menus::collections::{CollectionAction, CollectionList, display_name};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{GAP, PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

/// Each collection has [`PARTS`] item indexes, from `place * PARTS`.
const PARTS: u32 = 3;
const SHOW: u32 = 0;
const RENAME: u32 = 1;
const DELETE: u32 = 2;
/// Below the header's index.
const NEW: u32 = u32::MAX - 1;
const RUN_AGAIN: u32 = u32::MAX - 2;
const BACK: u32 = u32::MAX - 3;
/// "Open all" of the collection at `place` is `OPEN_ALL + place`.
const OPEN_ALL: u32 = 1 << 30;
/// Side of the rename and delete buttons, DIP.
const BUTTON: f64 = 22.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without a collection store or a folder.
    pub list: Option<CollectionList>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub folder_epoch: i64,
    pub action: CollectionAction,
}

pub fn key(revisions: &Revisions) -> Option<Revisions> {
    Some(Revisions {
        folder: revisions.folder,
        list: revisions.list,
        collections: revisions.collections,
        language: revisions.language,
        ..Revisions::default()
    })
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    Snapshot {
        list: vm.collection_list(),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(list) = &snapshot.list else {
        return;
    };
    out.section(out.text(WorkspaceText::PanelCollections));
    for (place, collection) in (0_u32..).zip(&list.items) {
        let first = place.saturating_mul(PARTS);
        let quick = eq_ignore_case(&collection.name, QUICK_COLLECTION);
        let row = out.row(ROW);
        let buttons = if quick { BUTTON + GAP } else { 3.0 * (BUTTON + GAP) };
        let name = display_name(&collection.name, out.language());
        let check = RectD {
            width: (row.width - buttons).max(0.0),
            ..row
        };
        let kind = ItemKind::Check {
            text: format!("{name} ({})", collection.in_folder),
            checked: collection.shown,
        };
        out.push(first, check, kind, list.can_show);
        // A long name is cut off in the row, and the count behind it with it.
        let full = if quick { name } else { collection.name.clone() };
        out.tooltip(first, format!("{full} ({})", collection.in_folder));
        let open = RectD {
            x: row.right() - if quick { BUTTON } else { 3.0 * BUTTON + 2.0 * GAP },
            width: BUTTON,
            ..row
        };
        let kind = ItemKind::Button {
            text: "\u{2197}".to_owned(),
            active: false,
        };
        let id = OPEN_ALL.saturating_add(place);
        out.push(id, open, kind, true);
        out.tooltip(id, out.text(WorkspaceText::OpenAll));
        if quick {
            continue;
        }
        for (part, from_right, glyph, tip) in [
            (RENAME, 2.0 * BUTTON + GAP, "\u{270E}", WorkspaceText::RenameCollection),
            (DELETE, BUTTON, "\u{2715}", WorkspaceText::DeleteCollection),
        ] {
            let rect = RectD {
                x: row.right() - from_right,
                width: BUTTON,
                ..row
            };
            let kind = ItemKind::Button {
                text: glyph.to_owned(),
                active: false,
            };
            out.push(first + part, rect, kind, true);
            out.tooltip(first + part, out.text(tip));
        }
    }
    let row = out.row(ROW);
    // The text of the menu entry, with the ellipsis of a command that asks.
    let text = feature_texts::text_for(out.language(), FeatureText::NewCollection);
    out.push(NEW, row, ItemKind::Button { text, active: false }, true);
    if list.list_shown {
        for (id, label) in [
            (RUN_AGAIN, WorkspaceText::RunAgain),
            (BACK, WorkspaceText::BackToFolder),
        ] {
            let row = out.row(ROW);
            let kind = ItemKind::Button {
                text: out.text(label),
                active: false,
            };
            out.push(id, row, kind, true);
        }
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let list = snapshot.list.as_ref()?;
    let action = if id.index == NEW {
        CollectionAction::New
    } else if id.index == RUN_AGAIN {
        CollectionAction::RunAgain
    } else if id.index == BACK {
        CollectionAction::LeaveList
    } else if let Some(place) = id.index.checked_sub(OPEN_ALL) {
        let collection = list.items.get(usize::try_from(place).ok()?)?;
        CollectionAction::OpenAll(collection.name.clone())
    } else {
        let collection = list.items.get(usize::try_from(id.index / PARTS).ok()?)?;
        let name = collection.name.clone();
        match id.index % PARTS {
            SHOW if list.can_show => CollectionAction::Show((!collection.shown).then_some(name)),
            RENAME => CollectionAction::Rename(name),
            DELETE => CollectionAction::Delete(name),
            _ => return None,
        }
    };
    Some(Action {
        folder_epoch: list.folder_epoch,
        action,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    // The photo only matters for a toggle, which this panel never sends.
    vm.apply_collection_action("", action.folder_epoch, &action.action)
}
