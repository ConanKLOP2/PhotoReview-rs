//! Rust-only (no C# counterpart): the "Bursts" panel of the Library: the button that looks for photos taken in a row
//! and one row for each run; a click selects it.

use crate::input::primitives::RectD;
use crate::localization::burst_texts;
use crate::viewmodels::main::{BurstsView, ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

/// The item indexes of the runs are their numbers; the fixed ones are above.
const FIND: u32 = 0x4000_0000;
const STOP: u32 = 0x4000_0001;
const PROGRESS: u32 = 0x4000_0002;
const MORE: u32 = 0x4000_0003;
const NONE: [u32; 3] = [0x4000_0010, 0x4000_0011, 0x4000_0012];
const WITHOUT_TIME: [u32; 3] = [0x4000_0013, 0x4000_0014, 0x4000_0015];
const UNREADABLE: [u32; 3] = [0x4000_0016, 0x4000_0017, 0x4000_0018];
const FAILED: [u32; 3] = [0x4000_0019, 0x4000_001A, 0x4000_001B];
const NOTE: [u32; 3] = [0x4000_001C, 0x4000_001D, 0x4000_001E];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without a source of photo details: the panel has no items.
    pub view: Option<BurstsView>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Find,
    Stop,
    Select { folder_epoch: i64, search: u64, run: usize },
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    Snapshot { view: vm.bursts_view() }
}

fn button(out: &mut PanelBuilder<'_>, index: u32, text: String, enabled: bool) {
    let rect = out.row(ROW);
    out.push(index, rect, ItemKind::Button { text, active: false }, enabled);
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(view) = &snapshot.view else {
        return;
    };
    let language = out.language().to_owned();
    out.section(burst_texts::panel(&language));
    if let Some((done, total)) = view.running {
        out.label(PROGRESS, burst_texts::progress(&language, done, total));
        button(out, STOP, burst_texts::stop(&language), true);
    } else {
        button(out, FIND, burst_texts::find(&language), view.can_find);
    }
    if view.failed {
        out.wrapped_label(FAILED, &burst_texts::failed(&language));
    }
    if let Some(result) = &view.result {
        for row in &result.rows {
            // A row number past `u32` cannot occur: a run has two photos of a list.
            let Ok(index) = u32::try_from(row.run) else {
                continue;
            };
            button(
                out,
                index,
                burst_texts::row(&language, row.photos, &row.time),
                view.selectable,
            );
            out.tooltip(index, row.names.clone());
        }
        if result.more > 0 {
            out.label(MORE, burst_texts::more(&language, result.more));
        }
        if result.rows.is_empty() {
            out.wrapped_label(NONE, &burst_texts::none_found(&language));
        }
        if result.without_time > 0 {
            out.wrapped_label(WITHOUT_TIME, &burst_texts::without_time(&language, result.without_time));
        }
        if result.unreadable > 0 {
            out.wrapped_label(UNREADABLE, &burst_texts::unreadable(&language, result.unreadable));
        }
    }
    out.wrapped_label(NOTE, &burst_texts::note(&language));
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let view = snapshot.view.as_ref()?;
    match id.index {
        FIND => Some(Action::Find),
        STOP => Some(Action::Stop),
        index => view
            .result
            .as_ref()?
            .rows
            .iter()
            .find(|row| u32::try_from(row.run).is_ok_and(|run| run == index))
            .map(|row| Action::Select {
                folder_epoch: view.folder_epoch,
                search: view.search,
                run: row.run,
            }),
    }
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    match *action {
        Action::Find => vm.find_bursts(),
        Action::Stop => vm.stop_bursts(),
        Action::Select {
            folder_epoch,
            search,
            run,
        } => vm.select_burst(folder_epoch, search, run),
    }
}
