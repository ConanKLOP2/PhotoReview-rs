//! Rust-only (no C# counterpart): the folders of the library. "Add this folder" below them; each folder with the day
//! of its last update, Update and Remove, and "Find folder again" when it is not there. While a scan runs, its counts
//! and Stop.

use crate::coordinators::library_scan::{RootState, ScanSummary};
use crate::input::primitives::RectD;
use crate::localization::search_texts::{self, SearchText};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions, RootAction, RootRow, RootsView};
use crate::workspace::builder::{GAP, PanelBuilder, ROW, hashed_index};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

/// The item indexes of the folders are below this; the fixed ones are above.
const NAMED: u32 = 0x4000_0000;
const ADD: u32 = 0x6000_0000;
const STOP: u32 = 0x6000_0001;
const PROGRESS: u32 = 0x6000_0002;
const NOTICE: u32 = 0x6000_0003;
/// Plus the place in the notes of the last scan.
const LAST: u32 = 0x6000_0010;

/// The items of one folder, see [`row_index`].
const PATH: u8 = 0;
const STATUS: u8 = 1;
const FIRST: u8 = 2;
const UPDATE: u8 = 3;
const REMOVE: u8 = 4;
const FIND: u8 = 5;
const CHANGED: u8 = 6;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without a library.
    pub view: Option<RootsView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub action: RootAction,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    Snapshot {
        view: vm.library_roots_view(),
    }
}

pub fn want(vm: &mut MainViewModel, visible: bool) -> ChangeSet {
    if visible {
        vm.want_library_roots();
    }
    ChangeSet::default()
}

/// The item index of the part `part` of the folder `path`: 0 the path, 3 Update, 4 Remove, 5 Find folder again,
/// 6 the note that it asks for an update.
pub fn row_index(path: &str, part: u8) -> u32 {
    hashed_index(&format!("{part}:{path}"), NAMED)
}

fn button(text: String) -> ItemKind {
    ItemKind::Button { text, active: false }
}

fn wide(out: &mut PanelBuilder<'_>, index: u32, text: String, enabled: bool) {
    let rect = out.row(ROW);
    out.push(index, rect, button(text.clone()), enabled);
    out.tooltip(index, text);
}

fn label(out: &mut PanelBuilder<'_>, index: u32, text: String) {
    out.label(index, text.clone());
    out.tooltip(index, text);
}

fn build_row(row: &RootRow, scanning: bool, language: &str, out: &mut PanelBuilder<'_>) {
    label(out, row_index(&row.path, PATH), row.path.clone());
    let away = match row.state {
        Some(RootState::Offline) => Some(SearchText::RootOffline),
        Some(RootState::Gone) => Some(SearchText::RootGone),
        Some(RootState::Online) | None => None,
    };
    let day = match &row.updated {
        Some(day) => SearchText::Updated { day },
        None => SearchText::NeverUpdated,
    };
    label(
        out,
        row_index(&row.path, STATUS),
        search_texts::text(language, away.unwrap_or(day)),
    );
    if away.is_none() && row.updated.is_none() {
        label(
            out,
            row_index(&row.path, FIRST),
            search_texts::text(language, SearchText::FirstScan),
        );
    }
    if away.is_none() && row.needs_update {
        label(
            out,
            row_index(&row.path, CHANGED),
            search_texts::text(language, SearchText::NeedsUpdate),
        );
    }
    let rect = out.row(ROW);
    let half = ((rect.width - GAP) / 2.0).max(0.0);
    for (part, x, text, enabled) in [
        (UPDATE, rect.x, SearchText::UpdateFolder, !scanning && away.is_none()),
        (REMOVE, rect.x + half + GAP, SearchText::RemoveFolder, !scanning),
    ] {
        let index = row_index(&row.path, part);
        let text = search_texts::text(language, text);
        out.push(index, RectD { x, width: half, ..rect }, button(text.clone()), enabled);
        out.tooltip(index, text);
    }
    if away.is_some() {
        let text = search_texts::text(language, SearchText::FindFolder);
        wide(out, row_index(&row.path, FIND), text, !scanning);
    }
}

fn last_notes(summary: &ScanSummary, language: &str) -> Vec<String> {
    let mut notes = Vec::new();
    for (count, note) in [
        (summary.failed, SearchText::PhotosUnread { count: summary.failed }),
        (
            summary.unreadable_folders,
            SearchText::FoldersUnread {
                count: summary.unreadable_folders,
            },
        ),
        (
            summary.unsaved_folders,
            SearchText::IndexesUnsaved {
                count: summary.unsaved_folders,
            },
        ),
        (
            summary.over_limit,
            SearchText::PhotosOverLimit {
                count: summary.over_limit,
            },
        ),
        (usize::from(summary.folder_limit_reached), SearchText::FolderLimit),
        (usize::from(summary.aborted), SearchText::ScanAborted),
    ] {
        if count > 0 {
            notes.push(search_texts::text(language, note));
        }
    }
    notes
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(view) = &snapshot.view else {
        return;
    };
    let language = out.language().to_owned();
    out.section(search_texts::text(&language, SearchText::LibraryTitle));
    if view.unreadable {
        label(
            out,
            NOTICE,
            search_texts::text(&language, SearchText::LibraryUnreadable),
        );
    }
    let scanning = view.progress.is_some();
    for row in &view.rows {
        build_row(row, scanning, &language, out);
    }
    if let Some((done, total)) = view.progress {
        label(out, PROGRESS, search_texts::progress(&language, done, total));
        wide(out, STOP, search_texts::text(&language, SearchText::StopScan), true);
    }
    if let Some(summary) = &view.last {
        for (place, note) in (0_u32..).zip(last_notes(summary, &language)) {
            label(out, LAST + place, note);
        }
    }
    let add = search_texts::text(&language, SearchText::AddFolder);
    wide(out, ADD, add, view.addable.is_some() && !scanning);
}

fn row_action(view: &RootsView, index: u32) -> Option<RootAction> {
    view.rows.iter().find_map(|row| {
        let path = || row.path.clone();
        if index == row_index(&row.path, UPDATE) {
            Some(RootAction::Update(path()))
        } else if index == row_index(&row.path, REMOVE) {
            Some(RootAction::Remove(path()))
        } else if index == row_index(&row.path, FIND) {
            Some(RootAction::FindAgain(path()))
        } else {
            None
        }
    })
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let view = snapshot.view.as_ref()?;
    let action = match id.index {
        ADD => view.addable.clone().map(RootAction::Add),
        STOP => Some(RootAction::Stop),
        index if index < NAMED => row_action(view, index),
        _ => None,
    }?;
    Some(Action { action })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    vm.apply_root_action(&action.action)
}
