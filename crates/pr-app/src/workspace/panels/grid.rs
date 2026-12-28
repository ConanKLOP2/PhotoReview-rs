//! Rust-only (no C# counterpart): the grid (step W8): square cells in rows over the whole centre. Only the cells on
//! screen are in the snapshot; the next screen is only listed for the thumbnail loader.
//!
//! The scroll offset is in the cells' rectangles already, and follows the current photo when that, the list, the size
//! of the area or the cell size changes ([`follow`]).

use crate::coordinators::thumbnail_loader::ThumbRequest;
use crate::input::primitives::{RectD, SizeD};
use crate::input::review_command::ReviewCommand;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions, SelectKind};
use crate::workspace::builder::{GROUP_GRID, PanelBuilder, PanelUi};
use crate::workspace::interact::Outcome;
use crate::workspace::layout::WorkspaceView;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::filmstrip::{self, Cell};
use crate::workspace::scene::ItemKind;
use crate::workspace::strip::GridGeometry;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub cells: Vec<Cell>,
    /// The screen after the cells.
    pub ahead: Vec<ThumbRequest>,
    /// Height of all rows.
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
    /// A double click: the photo, in the Loupe.
    Open {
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
    /// Ctrl+wheel: notches, positive away from the user.
    Resize {
        steps: i32,
    },
}

/// What the grid last scrolled to its current photo for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Followed {
    folder: i64,
    list: i32,
    index: i32,
    width: u64,
    height: u64,
    cell: u16,
}

impl Followed {
    /// The cell size it was made with, DIP.
    pub fn cell_dip(self) -> u16 {
        self.cell
    }
}

/// The grid of `count` photos in `area`.
pub fn geometry(area: RectD, count: usize, cell_dip: u16) -> GridGeometry {
    GridGeometry::new(
        SizeD {
            width: area.width,
            height: area.height,
        },
        count,
        f64::from(cell_dip),
    )
}

/// The key of [`follow`] as the view model is now.
pub fn followed(vm: &MainViewModel, area: RectD) -> Followed {
    let revisions = vm.workspace_revisions();
    Followed {
        folder: revisions.folder,
        list: revisions.list,
        index: revisions.index,
        width: area.width.to_bits(),
        height: area.height.to_bits(),
        cell: vm.workspace_chrome().settings.cell_dip,
    }
}

/// Scrolls the grid so that the current photo is on screen, when the photo, the list, the area or the cell size changed
/// since `last`. A scroll by the user stays until then.
pub fn follow(last: &mut Option<Followed>, ui: &mut PanelUi, vm: &MainViewModel, area: RectD) {
    let key = followed(vm, area);
    if *last == Some(key) || area.width <= 0.0 || area.height <= 0.0 {
        return;
    }
    *last = Some(key);
    let Ok(current) = usize::try_from(key.index) else {
        return;
    };
    let grid = geometry(area, vm.catalog().count(), key.cell);
    ui.scroll_to(GROUP_GRID, grid.content_height(), area.height, |scroll| {
        grid.reveal(current, scroll)
    });
}

/// One list for the loader from the grid's and the filmstrip's: the grid's first, each photo once, and nothing ahead
/// that is on screen already.
pub fn merge_requests(
    grid: (Vec<ThumbRequest>, Vec<ThumbRequest>),
    film: (Vec<ThumbRequest>, Vec<ThumbRequest>),
) -> (Vec<ThumbRequest>, Vec<ThumbRequest>) {
    let mut seen = std::collections::HashSet::new();
    let mut unique = |requests: Vec<ThumbRequest>| -> Vec<ThumbRequest> {
        requests
            .into_iter()
            .filter(|request| seen.insert(request.path.clone()))
            .collect()
    };
    let mut visible = unique(grid.0);
    visible.extend(unique(film.0));
    let mut ahead = unique(grid.1);
    ahead.extend(unique(film.1));
    (visible, ahead)
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, shell: &ShellSnapshot) -> Snapshot {
    let area = shell.grid_area;
    let count = vm.catalog().count();
    if area.width <= 0.0 || area.height <= 0.0 || count == 0 {
        return Snapshot::default();
    }
    let grid = geometry(area, count, vm.workspace_chrome().settings.cell_dip);
    let scroll = shell.grid_scroll.clamp(0.0, grid.max_scroll());
    let shown = grid.visible(scroll);
    let current = usize::try_from(vm.catalog().current_index()).ok();
    let cells = shown
        .clone()
        .filter_map(|index| {
            let cell = grid.cell(index, scroll);
            let rect = RectD {
                x: area.x + cell.x,
                y: area.y + cell.y,
                ..cell
            };
            filmstrip::cell_of(vm, index, rect, current == Some(index))
        })
        .collect();
    let ahead = (shown.end..shown.end.saturating_add(shown.len()).min(count))
        .map(|index| {
            let (path, stat) = filmstrip::request(vm, index);
            ThumbRequest { path, stat }
        })
        .collect();
    Snapshot {
        cells,
        ahead,
        content: grid.content_height(),
        folder: vm.workspace_revisions().folder,
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    if snapshot.cells.is_empty() {
        return;
    }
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
    let folder = snapshot.folder;
    let path = |index: u32| Some(snapshot.cell(index)?.path.clone());
    match *outcome {
        Outcome::Click { id, ctrl, shift, .. } => {
            let path = path(id.index)?;
            Some(match filmstrip::select_kind(ctrl, shift) {
                Some(kind) => Action::Select { path, folder, kind },
                None => Action::Show { path, folder },
            })
        }
        Outcome::DoubleClick(id) => Some(Action::Open {
            path: path(id.index)?,
            folder,
        }),
        Outcome::Context { id, .. } => Some(Action::Menu {
            path: path(id.index)?,
            folder,
        }),
        Outcome::Resize { group, steps } if group == GROUP_GRID => Some(Action::Resize { steps }),
        _ => None,
    }
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    match action {
        Action::Show { path, folder } | Action::Menu { path, folder } => vm.show_photo(path, *folder),
        Action::Select { path, folder, kind } => vm.select_photo(path, *folder, *kind),
        Action::Open { path, folder } => {
            // A cell of another folder load must not even leave the grid.
            if *folder != vm.workspace_revisions().folder {
                return ChangeSet::default();
            }
            let mut result = vm.show_photo(path, *folder);
            result.merge(vm.show_view(WorkspaceView::Loupe));
            result
        }
        Action::Resize { steps } => vm.apply_workspace_command(ReviewCommand::cell_size(steps.signum())),
    }
}
