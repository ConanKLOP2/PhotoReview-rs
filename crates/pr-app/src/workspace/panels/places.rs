//! Rust-only (no C# counterpart): the "Places" panel of the Library: where the photo on screen was taken, the button
//! that reads the folder, the switch that shows only photos with a place, and one row for each group of near photos; a
//! click selects it. No map is drawn here.

use std::sync::Arc;

use pr_core::metadata::gps::GeoPoint;
use pr_core::places::coordinates_text;

use crate::coordinators::locations::{CurrentPlace, PlacesView};
use crate::input::primitives::RectD;
use crate::localization::place_texts;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

/// The item indexes of the places are their row numbers; the fixed ones are above.
const COPY: u32 = 0x4000_0000;
const OPEN: u32 = 0x4000_0001;
const READ: u32 = 0x4000_0002;
const STOP: u32 = 0x4000_0003;
const PROGRESS: u32 = 0x4000_0004;
const ONLY: u32 = 0x4000_0005;
const COORDINATES: u32 = 0x4000_0006;
const ALTITUDE: u32 = 0x4000_0007;
const MORE: u32 = 0x4000_0008;
const NAMES: [u32; 3] = [0x4000_0010, 0x4000_0011, 0x4000_0012];
const STATE: [u32; 3] = [0x4000_0013, 0x4000_0014, 0x4000_0015];
const COUNTS: [u32; 3] = [0x4000_0016, 0x4000_0017, 0x4000_0018];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without the places: the panel has no items.
    pub view: Option<PlacesView>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Copy(GeoPoint),
    OpenMap(GeoPoint),
    Read,
    Stop,
    OnlyWithPlace(bool),
    Select { folder_epoch: i64, members: Arc<[String]> },
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    Snapshot { view: vm.places_view() }
}

fn button(out: &mut PanelBuilder<'_>, index: u32, text: String, enabled: bool) {
    let rect = out.row(ROW);
    out.push(index, rect, ItemKind::Button { text, active: false }, enabled);
}

fn current(out: &mut PanelBuilder<'_>, language: &str, place: &CurrentPlace) {
    match place {
        CurrentPlace::NoPhoto => {}
        CurrentPlace::Reading => out.wrapped_label(STATE, &place_texts::reading(language)),
        CurrentPlace::Absent => out.wrapped_label(STATE, &place_texts::no_place(language)),
        CurrentPlace::Unreadable => out.wrapped_label(STATE, &place_texts::unreadable(language)),
        CurrentPlace::Found { point, city, country } => {
            out.label(COORDINATES, coordinates_text(*point));
            if let Some(metres) = point.altitude {
                out.label(ALTITUDE, place_texts::altitude(language, metres));
            }
            let names: Vec<&str> = [city, country].into_iter().filter_map(|name| name.as_deref()).collect();
            if !names.is_empty() {
                out.wrapped_label(NAMES, &names.join(", "));
            }
            button(out, COPY, place_texts::copy(language), true);
            button(out, OPEN, place_texts::open_map(language), true);
            out.tooltip(OPEN, place_texts::open_map(language));
        }
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(view) = &snapshot.view else {
        return;
    };
    let language = out.language().to_owned();
    out.section(place_texts::panel(&language));
    current(out, &language, &view.current);
    if let Some((done, total)) = view.running {
        out.label(PROGRESS, place_texts::progress(&language, done, total));
        button(out, STOP, place_texts::stop(&language), true);
    } else {
        button(out, READ, place_texts::read_places(&language), view.can_read);
    }
    let summary = &view.summary;
    if summary.with + summary.without + summary.unreadable > 0 {
        let text = place_texts::counts(&language, summary.with, summary.without, summary.unreadable);
        out.wrapped_label(COUNTS, &text);
    }
    let rect = out.row(ROW);
    let switch = ItemKind::Check {
        text: place_texts::only_with_place(&language),
        checked: view.only_with_place,
    };
    out.push(ONLY, rect, switch, true);
    for (index, place) in (0u32..).zip(&summary.rows) {
        let text = place_texts::row(&place.name, place.members.len());
        let rect = out.row(ROW);
        out.push(index, rect, ItemKind::Row { text: text.clone() }, true);
        out.tooltip(index, text);
    }
    if summary.more > 0 {
        out.label(MORE, place_texts::more(&language, summary.more));
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let view = snapshot.view.as_ref()?;
    let point = match view.current {
        CurrentPlace::Found { point, .. } => Some(point),
        _ => None,
    };
    match id.index {
        COPY => point.map(Action::Copy),
        OPEN => point.map(Action::OpenMap),
        READ => Some(Action::Read),
        STOP => Some(Action::Stop),
        ONLY => Some(Action::OnlyWithPlace(!view.only_with_place)),
        index => usize::try_from(index)
            .ok()
            .and_then(|at| view.summary.rows.get(at))
            .map(|place| Action::Select {
                folder_epoch: view.folder_epoch,
                members: Arc::clone(&place.members),
            }),
    }
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    match action {
        Action::Copy(point) => vm.copy_place(*point),
        Action::OpenMap(point) => vm.open_place_map(*point),
        Action::Read => vm.read_all_places(),
        Action::Stop => vm.stop_places(),
        Action::OnlyWithPlace(on) => vm.set_place_filter(*on),
        Action::Select { folder_epoch, members } => vm.select_place(*folder_epoch, members),
    }
}

/// Reads the place of the photo on screen while the section is open.
pub fn want(vm: &mut MainViewModel, visible: bool) -> ChangeSet {
    vm.want_places(visible)
}
