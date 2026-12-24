//! Rust-only (no C# counterpart): the current folder among its siblings (step W12). The list comes from
//! [`FolderListCoordinator`]; a click on a sibling opens it with `open_folder`.

use crate::coordinators::folder_list::{FolderListCoordinator, FolderRow, sibling_lister};
use crate::input::primitives::RectD;
use crate::localization::workspace_texts::WorkspaceText;
use crate::misc::app_log::AppLog;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions, WorkspaceEvent};
use crate::workspace::builder::{PanelBuilder, ROW, hashed_index};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::{PanelKind, ShellSnapshot};
use crate::workspace::scene::ItemKind;

/// A worker's answer.
pub use crate::coordinators::folder_list::FolderListEvent as Event;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// The list is asked for and has not arrived.
    pub listing: bool,
    /// Empty without a folder, or when it could not be listed.
    pub rows: Vec<FolderRow>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    /// The folder to open.
    pub path: String,
    /// The row is marked: the folder on screen.
    pub current: bool,
}

/// The item index of the row of `path`: the list is replaced while a button is held down.
pub fn row_index(path: &str) -> u32 {
    hashed_index(path, 1 << 31)
}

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

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    vm.panel_states().folders.shown.clone()
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelFolders));
    if snapshot.rows.is_empty() {
        if snapshot.listing {
            out.label(0, out.text(WorkspaceText::ListingFolders));
        }
        return;
    }
    for row in &snapshot.rows {
        let index = row_index(&row.path);
        let rect = out.row(ROW);
        let kind = ItemKind::Check {
            text: row.name.clone(),
            checked: row.current,
        };
        out.push(index, rect, kind, true);
        if row.current {
            out.reveal(rect, row.path.clone());
        }
        // A long name is cut off in the row.
        out.tooltip(index, row.path.clone());
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = outcome else {
        return None;
    };
    let mut rows = snapshot.rows.iter().filter(|row| row_index(&row.path) == id.index);
    let row = rows.next()?;
    if rows.next().is_some() {
        // Two paths with one index: better nothing than the wrong folder.
        return None;
    }
    Some(Action {
        path: row.path.clone(),
        current: row.current,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    // The folder on screen is opened again only to take back a later choice that is still on its way.
    if action.current && !vm.other_open_pending(&action.path) {
        return ChangeSet::default();
    }
    match vm.open_folder(&action.path, None) {
        Ok(changes) => changes,
        Err(error) => {
            AppLog::global().error("Could not open the folder", Some(&error));
            ChangeSet::default()
        }
    }
}

/// What the view model keeps for the panel.
#[derive(Debug, Default)]
pub struct State {
    /// Made when the panel is first on screen with a folder.
    coordinator: Option<FolderListCoordinator>,
    shown: Snapshot,
}

impl State {
    /// The list, when it differs from the one shown. Asked at every refresh, so nothing is copied for a comparison.
    fn news(&self) -> Option<Snapshot> {
        let listing = self.coordinator.as_ref().is_some_and(FolderListCoordinator::is_listing);
        let list = self.coordinator.as_ref().and_then(FolderListCoordinator::current);
        let rows = list.map_or(&[][..], |list| list.rows.as_slice());
        (listing != self.shown.listing || rows != self.shown.rows).then(|| Snapshot {
            listing,
            rows: rows.to_vec(),
        })
    }
}

/// Lists the siblings of the shown folder while the panel is on screen.
pub fn want(vm: &mut MainViewModel, visible: bool) -> ChangeSet {
    let folder = visible.then(|| vm.shown_folder().map(str::to_owned)).flatten();
    if folder.is_some() && vm.panel_states().folders.coordinator.is_none() {
        let runner = vm.panel_runner();
        let send = vm.panel_sender();
        let coordinator = FolderListCoordinator::new(sibling_lister(), runner, move |event| {
            send(WorkspaceEvent::Folders(event));
        });
        vm.panel_states_mut().folders.coordinator = Some(coordinator);
    }
    if let Some(coordinator) = vm.panel_states_mut().folders.coordinator.as_mut() {
        coordinator.want(folder.as_deref());
    }
    publish(vm)
}

pub fn handle_event(vm: &mut MainViewModel, event: Event) -> ChangeSet {
    if let Some(coordinator) = vm.panel_states_mut().folders.coordinator.as_mut() {
        coordinator.complete(event);
    }
    publish(vm)
}

/// Reports the list when it differs from the one the panel was last told about.
fn publish(vm: &mut MainViewModel) -> ChangeSet {
    let state = &mut vm.panel_states_mut().folders;
    let Some(next) = state.news() else {
        return ChangeSet::default();
    };
    state.shown = next;
    vm.note_panel_data(PanelKind::Folders)
}
