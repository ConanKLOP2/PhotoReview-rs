//! Rust-only (no C# counterpart): the filmstrip (step W7): a header line (folder, position, file name) and one row of
//! square cells. Only the cells on screen are in the snapshot; the next screen is only listed for the thumbnail loader.
//!
//! `build` gets the whole strip: items in its top `FILMSTRIP_HEADER` are the header row; items below it are cells and
//! scroll sideways (`add_film`). The scroll offset is in the cells' rectangles already, and follows the current photo
//! when that, the list or the width changes ([`follow`]).

use std::sync::Arc;

use pr_core::abstractions::FileStat;
use pr_core::text::dotnet_path::{get_directory_name, get_file_name};
use pr_imaging::pixels::PixelBuffer;

use crate::coordinators::thumbnail_loader::ThumbRequest;
use crate::input::primitives::{RectD, SizeD};
use crate::viewmodels::main::{ChangeSet, MainViewModel, PhotoBadge, Revisions, SelectKind};
use crate::workspace::builder::{GROUP_FILM, PAD, PanelBuilder, PanelUi};
use crate::workspace::interact::Outcome;
use crate::workspace::layout::FILMSTRIP_HEADER;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;
use crate::workspace::strip::StripGeometry;

/// The item index of the header line; cells use their position in the list.
const HEADER_TEXT: u32 = u32::MAX - 1;

#[derive(Debug, Clone)]
pub struct Cell {
    /// Position in the visible list; the item index.
    pub index: u32,
    pub path: String,
    /// In client coordinates, scrolled.
    pub rect: RectD,
    pub current: bool,
    /// One of the selected photos.
    pub selected: bool,
    pub pixels: Option<Arc<PixelBuffer>>,
    pub badge: PhotoBadge,
    stat: Option<FileStat>,
}

impl Cell {
    /// A cell made without a view model, for the tests of the painters.
    #[doc(hidden)]
    pub fn detached(index: u32, rect: RectD, pixels: Option<Arc<PixelBuffer>>) -> Self {
        Self {
            index,
            path: String::new(),
            rect,
            current: false,
            selected: false,
            pixels,
            badge: PhotoBadge::default(),
            stat: None,
        }
    }

    /// What the thumbnail loader is asked for.
    pub(super) fn request(&self) -> ThumbRequest {
        ThumbRequest {
            path: self.path.clone(),
            stat: self.stat,
        }
    }
}

impl PartialEq for Cell {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index
            && self.path == other.path
            && self.rect == other.rect
            && self.current == other.current
            && self.selected == other.selected
            && self.badge == other.badge
            && self.stat == other.stat
            // A buffer's pixels never change.
            && self.pixels.as_ref().map(|p| p.id()) == other.pixels.as_ref().map(|p| p.id())
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// Empty without a photo.
    pub header: String,
    pub cells: Vec<Cell>,
    /// The screen after the cells.
    pub ahead: Vec<ThumbRequest>,
    /// Width of all cells.
    pub content: f64,
    /// The folder load the paths belong to.
    pub folder: i64,
}

impl Snapshot {
    /// What the thumbnail loader is asked for: the cells on screen, then the next screen.
    pub fn requests(&self) -> (Vec<ThumbRequest>, Vec<ThumbRequest>) {
        let visible = self.cells.iter().map(Cell::request).collect();
        (visible, self.ahead.clone())
    }

    fn cell(&self, index: u32) -> Option<&Cell> {
        self.cells.iter().find(|cell| cell.index == index)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Show {
        path: String,
        folder: i64,
    },
    /// Ctrl+click or Shift+click.
    Select {
        path: String,
        folder: i64,
        kind: SelectKind,
    },
    /// A right click: the photo is shown, then the window opens its menu.
    Menu {
        path: String,
        folder: i64,
    },
}

/// The list and width the strip last scrolled to its current photo for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Followed {
    folder: i64,
    list: i32,
    index: i32,
    width: u64,
}

fn geometry(cells: RectD, count: usize) -> StripGeometry {
    StripGeometry::new(
        SizeD {
            width: cells.width,
            height: cells.height,
        },
        count,
        cells.height,
    )
}

fn content_width(cells: RectD, count: usize) -> f64 {
    count as f64 * cells.height
}

/// Scrolls the strip so that the current photo is on screen, when the photo, the list or the width changed since `last`.
/// A scroll by the user stays until then.
pub fn follow(last: &mut Option<Followed>, ui: &mut PanelUi, vm: &MainViewModel, cells: RectD) {
    let revisions = vm.workspace_revisions();
    let key = Followed {
        folder: revisions.folder,
        list: revisions.list,
        index: revisions.index,
        width: cells.width.to_bits(),
    };
    if *last == Some(key) || cells.width <= 0.0 || cells.height <= 0.0 {
        return;
    }
    *last = Some(key);
    let Ok(current) = usize::try_from(revisions.index) else {
        return;
    };
    let count = vm.catalog().count();
    let strip = geometry(cells, count);
    ui.scroll_to(GROUP_FILM, content_width(cells, count), cells.width, |scroll| {
        strip.reveal(current, scroll)
    });
}

/// What a click with these modifiers selects; Shift wins over Ctrl. `None`: it only shows the photo.
pub(super) fn select_kind(ctrl: bool, shift: bool) -> Option<SelectKind> {
    if shift {
        Some(SelectKind::Range)
    } else {
        ctrl.then_some(SelectKind::Toggle)
    }
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub(super) fn request(vm: &MainViewModel, index: usize) -> (String, Option<FileStat>) {
    let catalog = vm.catalog();
    let path = catalog.path_at(index).to_owned();
    let stat = catalog.find(&path).and_then(|entry| {
        Some(FileStat {
            length: u64::try_from(entry.length?).ok()?,
            last_write_utc: entry.last_write_utc?,
        })
    });
    (path, stat)
}

/// The cell of photo `index` at `rect` (client coordinates, scrolled).
pub(super) fn cell_of(vm: &MainViewModel, index: usize, rect: RectD, current: bool) -> Option<Cell> {
    let (path, stat) = request(vm, index);
    Some(Cell {
        index: u32::try_from(index).ok()?,
        rect,
        current,
        selected: vm.is_selected(&path),
        pixels: vm.thumbnail_of(&path),
        badge: vm.photo_badge(&path),
        path,
        stat,
    })
}

fn header_of(vm: &MainViewModel) -> String {
    let catalog = vm.catalog();
    let Some(entry) = catalog.current() else {
        return String::new();
    };
    let path = entry.path();
    let folder = get_directory_name(path).unwrap_or_default();
    let folder = get_file_name(&folder);
    let position = catalog.current_index().saturating_add(1);
    // Before the name, which is what a narrow strip cuts off.
    let selected = vm
        .selected_count_label()
        .map(|label| format!("{label}  \u{b7}  "))
        .unwrap_or_default();
    format!(
        "{folder}  \u{b7}  {position}/{}  \u{b7}  {selected}{}",
        catalog.count(),
        get_file_name(path)
    )
}

pub fn read(vm: &MainViewModel, shell: &ShellSnapshot) -> Snapshot {
    let area = shell.film_area;
    let count = vm.catalog().count();
    if area.width <= 0.0 || area.height <= 0.0 || count == 0 {
        return Snapshot::default();
    }
    let strip = geometry(area, count);
    let scroll = shell.film_scroll.clamp(0.0, strip.max_scroll());
    let shown = strip.visible(scroll);
    let current = usize::try_from(vm.catalog().current_index()).ok();
    let cells = shown
        .clone()
        .filter_map(|index| {
            let cell = strip.cell(index, scroll);
            let rect = RectD {
                x: area.x + cell.x,
                y: area.y + cell.y,
                ..cell
            };
            cell_of(vm, index, rect, current == Some(index))
        })
        .collect();
    let ahead = (shown.end..shown.end.saturating_add(shown.len()).min(count))
        .map(|index| {
            let (path, stat) = request(vm, index);
            ThumbRequest { path, stat }
        })
        .collect();
    Snapshot {
        header: header_of(vm),
        cells,
        ahead,
        content: content_width(area, count),
        folder: vm.workspace_revisions().folder,
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    if snapshot.cells.is_empty() {
        return;
    }
    let area = out.area();
    let header = RectD {
        x: area.x + PAD,
        y: area.y,
        width: (area.width - 2.0 * PAD).max(0.0),
        height: FILMSTRIP_HEADER,
    };
    out.push(
        HEADER_TEXT,
        header,
        ItemKind::Label {
            text: snapshot.header.clone(),
        },
        true,
    );
    out.tooltip(HEADER_TEXT, snapshot.header.clone());
    for cell in &snapshot.cells {
        out.push(
            cell.index,
            cell.rect,
            ItemKind::Thumbnail {
                path: cell.path.clone(),
                selected: cell.selected,
                current: cell.current,
                marked: cell.badge.marked,
            },
            true,
        );
    }
    out.set_extent(snapshot.content);
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let (index, select, menu) = match *outcome {
        Outcome::Click { id, ctrl, shift, .. } => (id.index, select_kind(ctrl, shift), false),
        Outcome::Context { id, .. } => (id.index, None, true),
        _ => return None,
    };
    let path = snapshot.cell(index)?.path.clone();
    let folder = snapshot.folder;
    Some(if menu {
        Action::Menu { path, folder }
    } else if let Some(kind) = select {
        Action::Select { path, folder, kind }
    } else {
        Action::Show { path, folder }
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    match action {
        Action::Show { path, folder } | Action::Menu { path, folder } => vm.show_photo(path, *folder),
        Action::Select { path, folder, kind } => vm.select_photo(path, *folder, *kind),
    }
}
