//! The thumbnail grid of the workspace (`docs/WORKSPACE-PLAN.md`, W8). Rust-only, no C# counterpart. Temporary photos,
//! queued runners and a wait that ends when the test runs it: no test waits for time.

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use pr_app::coordinators::thumbnail_loader::ThumbRequest;
use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::viewmodels::main::{SelectKind, WorkspaceStore};
use pr_app::workspace::builder::{GROUP_GRID, PanelUi};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{WorkspaceView, compute};
use pr_app::workspace::panels::grid::{self, Action, Snapshot};
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SLIDER_KNOB_WIDTH, SceneItem, WidgetId};
use pr_app::workspace::snapshot::{FILTER_BAR_HEIGHT, PanelCache, compose, grid_area};
use pr_app::workspace::toolbar::cell_size;
use pr_core::settings::workspace_settings::{
    DEFAULT_CELL_DIP, LayoutChoice, MAX_CELL_DIP, MIN_CELL_DIP, WorkspaceSettings,
};
use support::main_env::MainEnv;

/// The waits of the thumbnails; held back until a test runs them.
const WAIT: &str = "PhotoReview.ThumbnailWait";
const CLIENT: SizeD = SizeD {
    width: 1024.0,
    height: 720.0,
};

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}

struct Rig {
    env: MainEnv,
    paths: Vec<String>,
}

impl Rig {
    /// `count` photos opened on the first, in the grid of the workspace.
    fn new(count: usize) -> Self {
        let mut env = MainEnv::new();
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        env.vm.set_thumbnail_delay(Arc::new(|_: Duration| {}));
        let names: Vec<String> = (0..count).map(|i| format!("{i:02}.jpg")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (folder, _) = env.images("album", &names);
        env.open(&folder);
        env.vm.show_view(WorkspaceView::Grid);
        env.settle();
        let paths = (0..env.vm.catalog().count())
            .map(|i| env.vm.catalog().path_at(i).to_owned())
            .collect();
        Self { env, paths }
    }

    /// Three columns of 180 with a margin of 10; one and a half rows are on screen.
    fn snapshot(&self, scroll: f64) -> Snapshot {
        let shell = ShellSnapshot {
            grid_area: area(),
            grid_scroll: scroll,
            ..ShellSnapshot::default()
        };
        match panels::read(PanelKind::Grid, &self.env.vm, &shell) {
            PanelSnapshot::Grid(snapshot) => snapshot,
            other => panic!("{other:?}"),
        }
    }

    fn index(&self) -> i32 {
        self.env.vm.catalog().current_index()
    }

    fn view(&self) -> WorkspaceView {
        self.env.vm.workspace_chrome().view
    }

    fn cell_dip(&self) -> u16 {
        self.env.vm.workspace_chrome().settings.cell_dip
    }

    /// What `outcome` does to the grid as it is on screen; false when it means nothing.
    fn send(&mut self, outcome: &Outcome) -> bool {
        let Some(action) = grid::action(outcome, None, &self.snapshot(0.0)) else {
            return false;
        };
        grid::apply(&mut self.env.vm, &action);
        self.env.settle();
        true
    }

    /// The composed scene of a client of this size, with the grid read for its place in it.
    fn scene(&self, client: SizeD) -> Vec<SceneItem> {
        let info = self.env.vm.workspace_frame_info();
        let layout = compute(client, 1.0, &info.chrome);
        let shell = ShellSnapshot {
            grid_area: grid_area(&layout, false),
            ..ShellSnapshot::default()
        };
        let mut cache = PanelCache::default();
        cache.refresh(&self.env.vm, &shell, &panels::visible(&info.chrome, &layout));
        compose(&info, &cache, &mut PanelUi::default(), client, 1.0, None)
            .scene
            .items()
            .map(|(item, _)| item.clone())
            .collect()
    }

    /// Everything runs except the wait of the selection.
    fn settle_before_the_rest(&mut self) {
        self.env.settle_holding("the photo", &[WAIT], |_| false);
    }
}

fn area() -> RectD {
    RectD {
        x: 100.0,
        y: 40.0,
        width: 560.0,
        height: 270.0,
    }
}

fn id(index: u32) -> WidgetId {
    WidgetId {
        owner: PanelKind::Grid.owner(),
        index,
    }
}

fn click(index: u32, ctrl: bool) -> Outcome {
    Outcome::Click {
        id: id(index),
        at: PointD::default(),
        ctrl,
        shift: false,
    }
}

fn shift_click(index: u32) -> Outcome {
    Outcome::Click {
        id: id(index),
        at: PointD::default(),
        ctrl: true,
        shift: true,
    }
}

fn of(items: &[SceneItem], kind: PanelKind) -> Vec<&SceneItem> {
    items.iter().filter(|item| item.id.owner == kind.owner()).collect()
}

#[test]
fn only_the_cells_on_screen_are_listed_with_the_next_screen_behind_them() {
    let rig = Rig::new(20);
    let snapshot = rig.snapshot(0.0);

    let shown: Vec<u32> = snapshot.cells.iter().map(|cell| cell.index).collect();
    assert_eq!(shown, [0, 1, 2, 3, 4, 5]);
    let (visible, ahead) = snapshot.requests();
    assert_eq!(visible.len(), 6);
    let ahead: Vec<String> = ahead.iter().map(|request| MainEnv::leaf(&request.path)).collect();
    assert_eq!(ahead, ["06.jpg", "07.jpg", "08.jpg", "09.jpg", "10.jpg", "11.jpg"]);
    assert_eq!((snapshot.cells[4].rect.x, snapshot.cells[4].rect.y), (290.0, 220.0));
    assert!(snapshot.cells[0].current && !snapshot.cells[1].current);
    assert_eq!(snapshot.content, 7.0 * 180.0);

    let end = rig.snapshot(1e9);
    assert_eq!(end.cells.last().map(|cell| cell.index), Some(19));
    assert!(end.ahead.is_empty());
}

#[test]
fn a_click_shows_ctrl_and_shift_select_and_a_right_click_names_its_own_photo() {
    let mut rig = Rig::new(6);

    assert!(rig.send(&click(2, false)));
    assert_eq!((rig.index(), rig.view()), (2, WorkspaceView::Grid));

    assert!(rig.send(&click(1, true)));
    assert_eq!(rig.env.vm.selected_photos(), rig.paths[1..3]);
    assert_eq!(rig.index(), 2, "selecting moves nowhere");
    let cells = rig.snapshot(0.0).cells;
    assert!(cells[1].selected && cells[2].selected && !cells[3].selected);
    assert!(!cells[1].badge.marked, "Ctrl+click no longer marks");

    // Shift wins over Ctrl: the range from the current photo replaces the set.
    assert!(rig.send(&shift_click(4)));
    assert_eq!(rig.env.vm.selected_photos(), rig.paths[2..5]);

    let right = Outcome::Context {
        id: id(3),
        at: PointD::default(),
    };
    let snapshot = rig.snapshot(0.0);
    assert_eq!(
        grid::action(&right, None, &snapshot),
        Some(Action::Menu {
            path: rig.paths[3].clone(),
            folder: snapshot.folder,
        })
    );
    assert!(rig.send(&right));
    assert_eq!((rig.index(), rig.view()), (3, WorkspaceView::Grid));
    assert_eq!(rig.env.vm.selected_count(), 3, "a selected cell keeps the set");
    assert!(!rig.send(&click(9, false)), "no such cell");
}

#[test]
fn a_double_click_opens_the_photo_in_the_loupe() {
    let mut rig = Rig::new(4);
    assert!(rig.send(&Outcome::DoubleClick(id(3))));
    assert_eq!((rig.index(), rig.view()), (3, WorkspaceView::Loupe));
}

#[test]
fn a_cell_of_another_folder_or_a_missing_photo_does_nothing() {
    let mut rig = Rig::new(4);
    let folder = rig.snapshot(0.0).folder;
    let path = rig.paths[2].clone();
    for action in [
        Action::Show {
            path: path.clone(),
            folder: folder - 1,
        },
        Action::Open {
            path: path.clone(),
            folder: folder - 1,
        },
        Action::Select {
            path,
            folder: folder - 1,
            kind: SelectKind::Toggle,
        },
        Action::Show {
            path: format!("{}x", rig.paths[2]),
            folder,
        },
    ] {
        grid::apply(&mut rig.env.vm, &action);
        rig.env.settle();
        assert_eq!((rig.index(), rig.view()), (0, WorkspaceView::Grid), "{action:?}");
        assert_eq!(rig.env.vm.selected_count(), 0, "{action:?}");
    }
}

#[test]
fn the_grid_follows_the_current_photo_and_keeps_a_scroll_of_the_user() {
    let mut rig = Rig::new(20);
    let mut ui = PanelUi::default();
    let mut followed = None;
    let mut follow = |rig: &Rig, ui: &mut PanelUi, place: RectD| {
        grid::follow(&mut followed, ui, &rig.env.vm, place);
        ui.scroll(GROUP_GRID)
    };
    assert_eq!(follow(&rig, &mut ui, area()), 0.0);

    // The last row ends at the bottom of the area.
    rig.env.vm.last();
    rig.env.settle();
    let end = 7.0 * 180.0 - 270.0;
    assert_eq!(follow(&rig, &mut ui, area()), end);

    assert!(ui.scroll_by(GROUP_GRID, -500.0));
    assert_eq!(follow(&rig, &mut ui, area()), end - 500.0, "the user's scroll stays");

    // Photo 2 is above, photo 18 below.
    let folder = rig.snapshot(0.0).folder;
    let path = rig.paths[2].clone();
    rig.env.vm.show_photo(&path, folder);
    rig.env.settle();
    assert_eq!(follow(&rig, &mut ui, area()), 0.0);
    rig.env.vm.step_by(16);
    rig.env.settle();
    assert_eq!(follow(&rig, &mut ui, area()), end);

    // Two columns: photo 18 is in the last of ten rows.
    let narrow = RectD { width: 400.0, ..area() };
    assert_eq!(follow(&rig, &mut ui, narrow), 10.0 * 180.0 - 270.0);
}

#[test]
fn a_selection_that_was_followed_already_does_not_scroll() {
    let mut rig = Rig::new(20);
    let mut ui = PanelUi::default();
    let mut followed = None;
    grid::follow(&mut followed, &mut ui, &rig.env.vm, area());

    // Photo 4 is only half on screen: a click on it must not move it away from a second click.
    assert!(rig.send(&click(4, false)));
    followed = Some(grid::followed(&rig.env.vm, area()));
    grid::follow(&mut followed, &mut ui, &rig.env.vm, area());

    assert_eq!(ui.scroll(GROUP_GRID), 0.0);
}

#[test]
fn ctrl_and_the_wheel_change_the_cell_size_within_its_limits() {
    let mut rig = Rig::new(4);
    let wheel = |steps: i32| Outcome::Resize {
        group: GROUP_GRID,
        steps,
    };
    let start = rig.cell_dip();
    assert!(rig.send(&wheel(1)));
    assert!(rig.cell_dip() > start);
    assert!(rig.send(&wheel(-1)));
    assert_eq!(rig.cell_dip(), start);

    for _ in 0..20 {
        rig.send(&wheel(1));
    }
    assert_eq!(rig.cell_dip(), MAX_CELL_DIP);
    for _ in 0..20 {
        rig.send(&wheel(-1));
    }
    assert_eq!(rig.cell_dip(), MIN_CELL_DIP);
    assert_eq!(rig.view(), WorkspaceView::Grid);
}

#[test]
fn the_size_slider_sets_the_cell_size_and_a_double_click_resets_it() {
    let mut rig = Rig::new(4);
    let read = |rig: &Rig| cell_size::read(&rig.env.vm, &ShellSnapshot::default());
    let slider = RectD {
        x: 50.0,
        y: 0.0,
        width: 104.0,
        height: 16.0,
    };
    let widget = WidgetId {
        owner: PanelKind::ToolCell.owner(),
        index: 0,
    };
    let track = slider.width - SLIDER_KNOB_WIDTH;
    for (share, want) in [
        (-1.0, MIN_CELL_DIP),
        (0.0, MIN_CELL_DIP),
        (0.5, (MIN_CELL_DIP + MAX_CELL_DIP) / 2),
        (1.0, MAX_CELL_DIP),
        (2.0, MAX_CELL_DIP),
    ] {
        let at = PointD {
            x: slider.x + SLIDER_KNOB_WIDTH / 2.0 + share * track,
            y: 8.0,
        };
        let drag = Outcome::Drag {
            id: widget,
            from: PointD::default(),
            at,
        };
        let action = cell_size::action(&drag, Some(slider), &read(&rig)).expect("a size");
        cell_size::apply(&mut rig.env.vm, &action);
        assert_eq!(rig.cell_dip(), want, "{share}");
    }

    let reset = cell_size::action(&Outcome::DoubleClick(widget), Some(slider), &read(&rig)).expect("a reset");
    cell_size::apply(&mut rig.env.vm, &reset);
    assert_eq!(rig.cell_dip(), DEFAULT_CELL_DIP);

    rig.env.vm.show_view(WorkspaceView::Loupe);
    rig.env.settle();
    assert_eq!(read(&rig), cell_size::Snapshot::default());
}

#[test]
fn the_size_slider_takes_the_place_of_the_zoom_buttons_in_the_grid_only() {
    let mut rig = Rig::new(4);
    for client in [
        CLIENT,
        SizeD {
            width: 320.0,
            height: 240.0,
        },
    ] {
        let items = rig.scene(client);
        assert!(of(&items, PanelKind::ToolZoom).is_empty(), "{client:?}");
        for item in of(&items, PanelKind::ToolCell) {
            assert!(matches!(item.kind, ItemKind::Slider { .. }));
            assert!(item.rect.x >= 0.0 && item.rect.right() <= client.width, "{item:?}");
        }
    }
    assert_eq!(of(&rig.scene(CLIENT), PanelKind::ToolCell).len(), 1);

    rig.env.vm.show_view(WorkspaceView::Loupe);
    rig.env.settle();
    let items = rig.scene(CLIENT);
    assert!(of(&items, PanelKind::ToolCell).is_empty());
    assert!(!of(&items, PanelKind::ToolZoom).is_empty());
}

#[test]
fn no_cell_stays_over_the_photo_after_leaving_the_grid() {
    let mut rig = Rig::new(8);
    let info = rig.env.vm.workspace_frame_info();
    let layout = compute(CLIENT, 1.0, &info.chrome);
    let shell = ShellSnapshot {
        grid_area: grid_area(&layout, false),
        ..ShellSnapshot::default()
    };
    let mut cache = PanelCache::default();
    cache.refresh(&rig.env.vm, &shell, &panels::visible(&info.chrome, &layout));
    let cells = |rig: &Rig, cache: &PanelCache| {
        let info = rig.env.vm.workspace_frame_info();
        compose(&info, cache, &mut PanelUi::default(), CLIENT, 1.0, None)
            .scene
            .items()
            .filter(|(item, _)| item.id.owner == PanelKind::Grid.owner())
            .count()
    };
    assert!(cells(&rig, &cache) > 0);

    // The panels are not read again yet.
    rig.env.vm.show_view(WorkspaceView::Loupe);
    assert_eq!(cells(&rig, &cache), 0);
}

#[test]
fn the_open_filter_bar_takes_its_room_above_the_cells() {
    let rig = Rig::new(8);
    let layout = compute(CLIENT, 1.0, &rig.env.vm.workspace_frame_info().chrome);
    let whole = grid_area(&layout, false);
    let below = grid_area(&layout, true);
    assert_eq!(whole, layout.image_area);
    assert_eq!(below.y, whole.y + FILTER_BAR_HEIGHT);
    assert_eq!(below.bottom(), whole.bottom());
    assert_eq!((below.x, below.width), (whole.x, whole.width));

    // A window lower than the bar.
    let mut low = layout;
    low.image_area.height = 10.0;
    assert_eq!(grid_area(&low, true).height, 0.0);
}

#[test]
fn a_row_step_starts_no_preload_before_the_selection_rests() {
    let mut rig = Rig::new(20);
    rig.env.preload.clear_events();

    rig.env.vm.step_by(3);
    rig.settle_before_the_rest();
    rig.env.vm.step_by(3);
    rig.settle_before_the_rest();
    assert_eq!(rig.index(), 6);
    assert!(rig.env.preload.preload_centers().is_empty());
    assert_eq!(rig.env.runner.count_of(WAIT), 1, "one wait for all steps");

    // The first wait ends for the older step: one more.
    assert!(rig.env.runner.run_tagged(WAIT));
    rig.env.pump();
    assert!(rig.env.preload.preload_centers().is_empty());

    assert!(rig.env.runner.run_tagged(WAIT));
    rig.env.pump();
    assert_eq!(rig.env.preload.preload_centers(), [6]);
}

#[test]
fn a_step_to_the_next_photo_preloads_at_once() {
    let mut rig = Rig::new(20);
    rig.env.preload.clear_events();
    rig.env.vm.step_by(1);
    rig.settle_before_the_rest();
    assert_eq!(rig.env.preload.preload_centers(), [1]);

    rig.env.vm.show_view(WorkspaceView::Loupe);
    rig.settle_before_the_rest();
    rig.env.preload.clear_events();
    rig.env.vm.step_by(3);
    rig.settle_before_the_rest();
    assert_eq!(rig.env.preload.preload_centers(), [4], "only the grid waits");
}

#[test]
fn a_rest_that_ends_during_the_next_load_preloads_only_the_new_photo() {
    let mut rig = Rig::new(20);
    rig.env.preload.clear_events();
    rig.env.vm.step_by(3);
    rig.settle_before_the_rest();

    // The photo of the held preload is left before the wait ends.
    rig.env.vm.step_by(1);
    assert!(rig.env.runner.run_tagged(WAIT));
    rig.env.settle();

    assert_eq!(rig.index(), 4);
    assert_eq!(rig.env.preload.preload_centers(), [4]);
}

#[test]
fn a_folder_opened_in_the_grid_stays_in_the_grid() {
    let mut rig = Rig::new(4);
    let (folder, files) = rig.env.images("other", &["x.jpg", "y.jpg"]);
    rig.env.open(&folder);

    assert_eq!(rig.view(), WorkspaceView::Grid);
    let snapshot = rig.snapshot(0.0);
    let shown: Vec<&str> = snapshot.cells.iter().map(|cell| cell.path.as_str()).collect();
    assert_eq!(shown.len(), files.len());
    assert!(snapshot.cells[0].current);
    // The photo behind the grid is on screen for the parts that wait for it.
    assert!(rig.env.vm.presenter().current_presented_path().is_some());
}

#[test]
fn the_loader_gets_each_photo_once_and_the_cells_of_the_grid_first() {
    let list = |names: &[&str]| -> Vec<ThumbRequest> {
        names
            .iter()
            .map(|name| ThumbRequest {
                path: (*name).to_owned(),
                stat: None,
            })
            .collect()
    };
    let (visible, ahead) = grid::merge_requests(
        (list(&["a", "b"]), list(&["c", "d"])),
        (list(&["b", "c"]), list(&["d", "a", "e"])),
    );
    let names = |requests: &[ThumbRequest]| -> Vec<String> { requests.iter().map(|r| r.path.clone()).collect() };
    assert_eq!(names(&visible), ["a", "b", "c"]);
    assert_eq!(names(&ahead), ["d", "e"]);
}

#[test]
fn arrived_thumbnails_read_only_the_panels_with_cells() {
    let rig = Rig::new(20);
    let info = rig.env.vm.workspace_frame_info();
    let layout = compute(
        SizeD {
            width: 1400.0,
            height: 900.0,
        },
        1.0,
        &info.chrome,
    );
    let shell = ShellSnapshot {
        grid_area: grid_area(&layout, false),
        ..ShellSnapshot::default()
    };
    let visible = panels::visible(&info.chrome, &layout);
    let mut cache = PanelCache::default();
    cache.refresh(&rig.env.vm, &shell, &visible);
    let before: Vec<u64> = visible.iter().map(|&kind| cache.reads(kind)).collect();

    assert!(!cache.refresh_thumbnails(&rig.env.vm, &shell), "nothing arrived");

    let read: Vec<PanelKind> = visible
        .iter()
        .zip(before)
        .filter(|&(&kind, before)| cache.reads(kind) != before)
        .map(|(&kind, _)| kind)
        .collect();
    let cells: Vec<PanelKind> = visible
        .iter()
        .copied()
        .filter(|kind| matches!(kind, PanelKind::Grid | PanelKind::Filmstrip))
        .collect();
    assert!(cells.contains(&PanelKind::Grid));
    assert_eq!(read, cells);
}
