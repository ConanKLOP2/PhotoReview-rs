//! Rust-only (no C# counterpart): the "People" panel of the Library. Off, it has one text and the button that asks to
//! turn it on. On, it finds the faces of the open folder or list and shows one tile for each person: a face, the name
//! and the photo count. A click shows the photos of the person, a right click the actions.

use crate::input::primitives::RectD;
use crate::localization::face_texts;
use crate::viewmodels::main::{ChangeSet, MainViewModel, PeopleContent, PeopleView, PersonTile, Revisions};
use crate::workspace::builder::{GAP, PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::filmstrip::Cell;
use crate::workspace::scene::ItemKind;

/// Side of the face of a tile, DIP.
pub const TILE: f64 = 56.0;
/// Width of the button that opens the actions.
const MORE_BUTTON: f64 = 22.0;
/// Persons shown; the others are only counted.
pub const MAX_TILES: usize = 200;

/// The item index of a face is the place of its person; the rows beside it and the merge targets add these.
pub const NAME: u32 = 0x1000_0000;
pub const ACTIONS: u32 = 0x2000_0000;
pub const TARGET: u32 = 0x3000_0000;
/// The fixed items.
pub const TURN_ON: u32 = 0x4000_0000;
pub const TURN_OFF: u32 = 0x4000_0001;
pub const DELETE_ALL: u32 = 0x4000_0002;
pub const SCAN: u32 = 0x4000_0003;
pub const STOP: u32 = 0x4000_0004;
pub const REJECT: u32 = 0x4000_0005;
pub const BACK: u32 = 0x4000_0006;
pub const RENAME: u32 = 0x4000_0007;
pub const MERGE: u32 = 0x4000_0008;
pub const DELETE_PERSON: u32 = 0x4000_0009;
pub const CLOSE_MENU: u32 = 0x4000_000A;
const PROGRESS: u32 = 0x4000_000B;
const STATUS: u32 = 0x4000_000C;
const NONE_YET: u32 = 0x4000_000D;
const OVERFLOW: u32 = 0x4000_000E;
const WHICH: u32 = 0x4000_000F;
/// The first index of a text of several lines.
const TEXT: u32 = 0x4100_0000;
const NOTE: u32 = 0x4200_0000;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without the face store: the panel has no items.
    pub view: Option<PeopleView>,
    /// The faces of the tiles, by the item index of their picture.
    pub cells: Vec<Cell>,
}

impl Snapshot {
    /// The person of the tile `index` that has no picture yet.
    pub fn without_picture(&self, index: u32) -> Option<u32> {
        let at = usize::try_from(index).ok()?;
        if self.cells.get(at)?.pixels.is_some() {
            return None;
        }
        self.view.as_ref()?.tiles.get(at).map(|tile| tile.id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    TurnOn,
    TurnOff,
    DeleteAll,
    Scan,
    Stop,
    Show(u32),
    /// Opens the actions of a person (`merging`: asks for the other one), or closes them.
    Menu(Option<(u32, bool)>),
    Rename(u32),
    Merge {
        into: u32,
        from: u32,
    },
    DeletePerson(u32),
    Reject(u32),
    Back,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let view = vm.people_view();
    let cells = view.as_ref().map_or_else(Vec::new, |view| {
        (0u32..)
            .zip(view.tiles.iter().take(MAX_TILES))
            .map(|(index, tile)| Cell::detached(index, RectD::default(), vm.face_picture(tile.id)))
            .collect()
    });
    Snapshot { view, cells }
}

fn button(out: &mut PanelBuilder<'_>, index: u32, text: String, enabled: bool) {
    let rect = out.row(ROW);
    out.push(
        index,
        rect,
        ItemKind::Button {
            text: text.clone(),
            active: false,
        },
        enabled,
    );
    out.tooltip(index, text);
}

fn name_of<'a>(language: &str, tile: &'a PersonTile) -> std::borrow::Cow<'a, str> {
    if tile.name.is_empty() {
        face_texts::unnamed(language).into()
    } else {
        tile.name.as_str().into()
    }
}

fn tile_row(out: &mut PanelBuilder<'_>, index: u32, tile: &PersonTile, listed: bool) {
    let language = out.language().to_owned();
    let name = name_of(&language, tile);
    let tip = face_texts::tile_tip(&language, &name, tile.photos);
    let row = out.row(TILE);
    let picture = RectD {
        width: TILE.min(row.width),
        ..row
    };
    let kind = ItemKind::Thumbnail {
        path: format!("person:{}", tile.id),
        selected: false,
        current: listed,
        marked: false,
    };
    out.push(index, picture, kind, true);
    out.tooltip(index, tip.clone());
    let more = RectD {
        x: row.right() - MORE_BUTTON,
        y: row.y + (TILE - ROW) / 2.0,
        width: MORE_BUTTON,
        height: ROW,
    };
    let text = RectD {
        x: picture.right() + GAP,
        width: (more.x - picture.right() - 2.0 * GAP).max(0.0),
        ..more
    };
    let kind = ItemKind::Row {
        text: face_texts::tile(&name, tile.photos),
    };
    out.push(NAME + index, text, kind, true);
    out.tooltip(NAME + index, tip);
    let kind = ItemKind::Button {
        text: "\u{22EF}".to_owned(),
        active: false,
    };
    out.push(ACTIONS + index, more, kind, true);
    out.tooltip(ACTIONS + index, face_texts::more_actions(&language));
}

fn menu(out: &mut PanelBuilder<'_>, view: &PeopleView, id: u32, merging: bool) {
    let language = out.language().to_owned();
    if !merging {
        button(out, RENAME, face_texts::rename(&language), true);
        button(out, MERGE, face_texts::merge(&language), view.tiles.len() > 1);
        button(out, DELETE_PERSON, face_texts::delete_person(&language), true);
        button(out, CLOSE_MENU, face_texts::close_menu(&language), true);
        return;
    }
    out.label(WHICH, face_texts::merge_into_which(&language));
    for (index, other) in (0u32..).zip(view.tiles.iter().take(MAX_TILES)) {
        if other.id != id {
            let text = face_texts::tile(&name_of(&language, other), other.photos);
            let rect = out.row(ROW);
            out.push(TARGET + index, rect, ItemKind::Row { text: text.clone() }, true);
            out.tooltip(TARGET + index, text);
        }
    }
    button(out, CLOSE_MENU, face_texts::cancel(&language), true);
}

fn people(out: &mut PanelBuilder<'_>, view: &PeopleView) {
    let language = out.language().to_owned();
    if let Some(scan) = view.scan {
        let text = if scan.stopping {
            face_texts::stopping(&language)
        } else {
            face_texts::progress(&language, scan.done, scan.total)
        };
        out.label(PROGRESS, text);
        button(out, STOP, face_texts::stop(&language), !scan.stopping);
    } else {
        button(out, SCAN, face_texts::find(&language), view.can_scan);
    }
    if let Some(note) = &view.note {
        out.whole_label(NOTE, note);
    }
    if view.listed.is_some() {
        button(out, REJECT, face_texts::not_this_person(&language), view.can_reject);
        button(out, BACK, face_texts::back(&language), true);
    }
    if view.tiles.is_empty() && view.scan.is_none() {
        out.label(NONE_YET, face_texts::none_yet(&language));
    }
    for (index, tile) in (0u32..).zip(view.tiles.iter().take(MAX_TILES)) {
        tile_row(out, index, tile, view.listed == Some(tile.id));
        if let Some((id, merging)) = view.menu
            && id == tile.id
        {
            menu(out, view, id, merging);
        }
    }
    if view.tiles.len() > MAX_TILES {
        out.label(OVERFLOW, face_texts::more(&language, view.tiles.len() - MAX_TILES));
    }
    button(out, TURN_OFF, face_texts::turn_off(&language), true);
    button(out, DELETE_ALL, face_texts::delete_all(&language), true);
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(view) = &snapshot.view else {
        return;
    };
    let language = out.language().to_owned();
    out.section(face_texts::panel(&language));
    match view.content {
        PeopleContent::Loading => out.label(STATUS, face_texts::reading(&language)),
        PeopleContent::Unreadable => {
            out.whole_label(TEXT, &face_texts::unreadable(&language));
            button(out, DELETE_ALL, face_texts::delete_all(&language), true);
        }
        PeopleContent::Off => {
            out.whole_label(TEXT, &face_texts::off(&language));
            button(out, TURN_ON, face_texts::turn_on(&language), true);
            // Always there: faces can be left on disk when no person is, as after a wipe that could not delete a file.
            button(out, DELETE_ALL, face_texts::delete_all(&language), true);
        }
        PeopleContent::On => people(out, view),
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let (id, context) = match *outcome {
        Outcome::Click { id, .. } => (id, false),
        Outcome::Context { id, .. } => (id, true),
        _ => return None,
    };
    let view = snapshot.view.as_ref()?;
    let tile = |index: u32| {
        usize::try_from(index)
            .ok()
            .and_then(|at| view.tiles.get(at))
            .map(|tile| tile.id)
    };
    let open = view.menu.map(|(id, _)| id);
    let index = id.index;
    if index < TURN_ON {
        let place = index % NAME;
        let person = tile(place)?;
        return Some(match index - place {
            TARGET if !context => Action::Merge {
                into: person,
                from: open?,
            },
            TARGET => return None,
            ACTIONS if !context && open == Some(person) => Action::Menu(None),
            ACTIONS => Action::Menu(Some((person, false))),
            _ if context => Action::Menu(Some((person, false))),
            _ => Action::Show(person),
        });
    }
    if context {
        return None;
    }
    Some(match index {
        TURN_ON => Action::TurnOn,
        TURN_OFF => Action::TurnOff,
        DELETE_ALL => Action::DeleteAll,
        SCAN => Action::Scan,
        STOP => Action::Stop,
        REJECT => Action::Reject(view.listed?),
        BACK => Action::Back,
        RENAME => Action::Rename(open?),
        MERGE => Action::Menu(Some((open?, true))),
        DELETE_PERSON => Action::DeletePerson(open?),
        CLOSE_MENU => Action::Menu(None),
        _ => return None,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    match *action {
        Action::TurnOn => vm.turn_people_on(),
        Action::TurnOff => vm.turn_people_off(),
        Action::DeleteAll => vm.delete_all_faces(),
        Action::Scan => vm.find_faces(),
        Action::Stop => vm.stop_face_scan(),
        Action::Show(id) => vm.show_person(id),
        Action::Menu(menu) => vm.open_person_menu(menu),
        Action::Rename(id) => vm.rename_person(id),
        Action::Merge { into, from } => vm.merge_people(into, from),
        Action::DeletePerson(id) => vm.delete_person(id),
        Action::Reject(id) => vm.reject_current_face(id),
        Action::Back => vm.leave_list_view(),
    }
}

/// Reads the face store while the section is open.
pub fn want(vm: &mut MainViewModel, visible: bool) -> ChangeSet {
    vm.want_people(visible)
}
