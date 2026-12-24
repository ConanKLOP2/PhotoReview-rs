//! Rust-only (no C# counterpart): the filter list (step W11): the "Filter and sort" submenu of the right-click menu
//! flattened into rows, so that the values, their counts and what a click does are the menu's. Nothing is read by
//! showing it.

use crate::input::primitives::RectD;
use crate::localization::workspace_texts::WorkspaceText;
use crate::menus::library::{self, FacetValue, LibraryAction, LibraryMenu};
use crate::menus::model::{MenuItemKind, MenuItemModel};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

/// The item indexes of the rows that do nothing start here; those of the others are below it.
const PLAIN: u32 = 0x8000_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Note,
    Heading,
    Toggle,
    Command,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub kind: RowKind,
    pub text: String,
    pub checked: bool,
    pub enabled: bool,
    pub action: Option<LibraryAction>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub folder_epoch: i64,
    /// Empty without a metadata index or a photo.
    pub rows: Vec<Row>,
    /// The last filter matched no photo.
    pub no_match: bool,
}

/// Also the action of the sort segment and of the filter bar.
#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub folder_epoch: i64,
    pub action: LibraryAction,
}

/// The item index of a row, made from what it does: values are inserted in sorted order while they are read, and a
/// press on one must never be released as another.
pub fn value_index(action: &LibraryAction) -> u32 {
    const OFFSET: u32 = 0x811C_9DC5;
    const PRIME: u32 = 0x0100_0193;
    // FNV-1a: the multiplication wraps by definition of the hash.
    let hash = format!("{action:?}")
        .bytes()
        .fold(OFFSET, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(PRIME));
    hash & (PLAIN - 1)
}

pub fn key(revisions: &Revisions) -> Option<Revisions> {
    Some(Revisions {
        folder: revisions.folder,
        list: revisions.list,
        collections: revisions.collections,
        language: revisions.language,
        library: revisions.library,
        ..Revisions::default()
    })
}

fn flatten(items: &[MenuItemModel], menu: &LibraryMenu, rows: &mut Vec<Row>) {
    for item in items {
        let action = menu.action(&item.id).cloned();
        let kind = match item.kind {
            MenuItemKind::Separator => continue,
            MenuItemKind::Submenu => RowKind::Heading,
            MenuItemKind::Toggle => RowKind::Toggle,
            MenuItemKind::Command if action.is_some() => RowKind::Command,
            MenuItemKind::Command => RowKind::Note,
        };
        rows.push(Row {
            kind,
            text: item.text.clone(),
            checked: kind == RowKind::Toggle && item.is_checked,
            enabled: item.is_enabled,
            action,
        });
        flatten(&item.children, menu, rows);
    }
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some(state) = vm.library_menu_state() else {
        return Snapshot::default();
    };
    let menu = library::entries(&state);
    let mut rows = Vec::new();
    if let Some(submenu) = menu.items.iter().find(|item| item.id == library::SUBMENU_ID) {
        flatten(&submenu.children, &menu, &mut rows);
    }
    Snapshot {
        folder_epoch: state.folder_epoch,
        rows,
        no_match: vm.library_no_match(),
    }
}

/// The hover text of a ticking row: a camera, lens or label whole, as the row may have cut it off.
fn tip(row: &Row) -> Option<String> {
    if row.kind != RowKind::Toggle {
        return None;
    }
    Some(match &row.action {
        Some(LibraryAction::Toggle(
            FacetValue::Camera(value) | FacetValue::Lens(value) | FacetValue::Label(Some(value)),
        )) => value.clone(),
        _ => row.text.clone(),
    })
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    if snapshot.rows.is_empty() {
        return;
    }
    out.section(out.text(WorkspaceText::PanelFilters));
    let mut plain = PLAIN;
    let mut next_plain = || {
        let index = plain;
        plain = plain.saturating_add(1);
        index
    };
    if snapshot.no_match {
        let text = out.text(WorkspaceText::NoMatch);
        out.label(next_plain(), text);
    }
    for row in &snapshot.rows {
        let index = row.action.as_ref().map_or_else(&mut next_plain, value_index);
        let text = match row.action {
            Some(LibraryAction::Read) => out.text(WorkspaceText::ReadPhotoDetails),
            Some(LibraryAction::Clear) => out.text(WorkspaceText::ClearFilters),
            _ => row.text.clone(),
        };
        let (kind, enabled) = match row.kind {
            RowKind::Note | RowKind::Heading => (ItemKind::Label { text }, true),
            RowKind::Toggle => (
                ItemKind::Check {
                    text,
                    checked: row.checked,
                },
                row.enabled,
            ),
            RowKind::Command => (ItemKind::Button { text, active: false }, row.enabled),
        };
        let rect = out.row(ROW);
        out.push(index, rect, kind, enabled);
        if let Some(tip) = tip(row) {
            out.tooltip(index, tip);
        }
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let row = snapshot.rows.iter().find(|row| {
        row.action
            .as_ref()
            .is_some_and(|action| value_index(action) == id.index)
    })?;
    if !row.enabled {
        return None;
    }
    Some(Action {
        folder_epoch: snapshot.folder_epoch,
        action: row.action.clone()?,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    vm.apply_library_action(action.folder_epoch, &action.action)
}
