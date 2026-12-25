//! The filmstrip and the thumbnails of the workspace (`docs/WORKSPACE-PLAN.md`, W7). Rust-only, no C# counterpart. Fake
//! thumbnail source and preload gate, queued runners, temporary photos: no test waits for time or for a thread.

use crate::support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::metadata_index::PreloadGate;
use pr_app::coordinators::thumbnail_loader::{
    Effort, Loaded, Thumb, ThumbOrigin, ThumbRequest, ThumbnailLoader, ThumbnailSource,
};
use pr_app::input::primitives::{PointD, RectD};
use pr_app::viewmodels::main::{ChangeSet, WorkspaceStore};
use pr_app::workspace::builder::{GROUP_FILM, PanelUi};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::panels::filmstrip::{self, Action, Snapshot};
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::WidgetId;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use support::main_env::{MainEnv, ManualRunner};

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}

struct IdleGate;

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

/// Answers every load with a small picture, or with [`Loaded::Later`] at [`Effort::Full`] when `busy`.
#[derive(Default)]
struct Source {
    busy: bool,
    loads: Mutex<Vec<(String, Effort)>>,
}

impl ThumbnailSource for Source {
    fn load(&self, request: &ThumbRequest, effort: Effort, _cancel: &CancelToken) -> Loaded {
        self.loads.lock().unwrap().push((MainEnv::leaf(&request.path), effort));
        if self.busy {
            return if effort == Effort::Full {
                Loaded::Later
            } else {
                Loaded::Nothing
            };
        }
        Loaded::Thumb(Thumb {
            pixels: Arc::new(PixelBuffer::allocate(4, 4, PixelLayout::Bgr32).unwrap()),
            stat: request.stat,
            origin: ThumbOrigin::Embedded,
        })
    }
}

struct Rig {
    env: MainEnv,
    source: Arc<Source>,
    workers: Arc<ManualRunner>,
    made: Arc<AtomicUsize>,
    paths: Vec<String>,
}

impl Rig {
    /// `count` photos opened in the workspace layout.
    fn new(count: usize, busy: bool) -> Self {
        Self::with_budget(count, busy, 1 << 20)
    }

    /// `budget`: bytes of the thumbnails in RAM.
    fn with_budget(count: usize, busy: bool, budget: i64) -> Self {
        let mut env = MainEnv::new();
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let source = Arc::new(Source {
            busy,
            ..Source::default()
        });
        let workers = ManualRunner::new();
        let made = Arc::new(AtomicUsize::new(0));
        let (load_from, run_on, count_made) = (Arc::clone(&source), Arc::clone(&workers), Arc::clone(&made));
        env.vm.set_thumbnails(Box::new(move |report| {
            count_made.fetch_add(1, Ordering::SeqCst);
            ThumbnailLoader::new(load_from, Arc::new(IdleGate), run_on, budget, report).ok()
        }));
        env.vm.set_thumbnail_delay(Arc::new(|_: Duration| {}));
        let names: Vec<String> = (0..count).map(|i| format!("{i:02}.jpg")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (folder, _) = env.images("album", &names);
        env.open(&folder);
        let paths = (0..env.vm.catalog().count())
            .map(|i| env.vm.catalog().path_at(i).to_owned())
            .collect();
        Self {
            env,
            source,
            workers,
            made,
            paths,
        }
    }

    /// A strip 200 wide: three cells of 92 are on screen.
    fn snapshot(&self, scroll: f64) -> Snapshot {
        let shell = ShellSnapshot {
            film_area: cells(),
            film_scroll: scroll,
            ..ShellSnapshot::default()
        };
        match panels::read(PanelKind::Filmstrip, &self.env.vm, &shell) {
            PanelSnapshot::Filmstrip(snapshot) => snapshot,
            other => panic!("{other:?}"),
        }
    }

    fn want(&mut self) {
        let (visible, ahead) = self.snapshot(0.0).requests();
        self.env.vm.want_thumbnails(visible, ahead);
    }

    fn cell(&self, index: usize) -> ThumbRequest {
        ThumbRequest {
            path: self.paths[index].clone(),
            stat: None,
        }
    }

    /// Runs the loader's workers and takes their answers one by one; returns what each changed.
    fn answers(&mut self) -> Vec<ChangeSet> {
        self.workers.run_all();
        self.take_answers()
    }

    fn take_answers(&mut self) -> Vec<ChangeSet> {
        let events = self.env.inbox.drain();
        events
            .into_iter()
            .map(|event| {
                self.env.inbox.send(event);
                self.env.vm.pump()
            })
            .collect()
    }

    /// Runs the loader's workers and everything their answers start, until nothing is left.
    fn drain(&mut self) {
        for _ in 0..16 {
            self.workers.run_all();
            self.env.pump();
            self.env.runner.run_all();
            self.env.pump();
        }
    }
}

fn cells() -> RectD {
    RectD {
        x: 0.0,
        y: 20.0,
        width: 200.0,
        height: 92.0,
    }
}

fn click(index: u32, ctrl: bool) -> Outcome {
    Outcome::Click {
        id: WidgetId {
            owner: PanelKind::Filmstrip.owner(),
            index,
        },
        at: PointD::default(),
        ctrl,
        shift: false,
    }
}

#[test]
fn only_the_cells_on_screen_are_listed_with_the_next_screen_behind_them() {
    let rig = Rig::new(12, false);
    let snapshot = rig.snapshot(0.0);

    let shown: Vec<u32> = snapshot.cells.iter().map(|cell| cell.index).collect();
    assert_eq!(shown, [0, 1, 2]);
    let ahead: Vec<String> = snapshot.ahead.iter().map(|r| MainEnv::leaf(&r.path)).collect();
    assert_eq!(ahead, ["03.jpg", "04.jpg", "05.jpg"]);
    assert!(snapshot.cells[0].current);
    assert!(snapshot.header.contains("1/12"), "{}", snapshot.header);
    assert!(snapshot.header.contains("album"), "{}", snapshot.header);
    assert!(snapshot.header.contains("00.jpg"), "{}", snapshot.header);
    assert_eq!(snapshot.cells[1].rect.x, 92.0);
    assert_eq!(snapshot.cells[1].rect.y, 20.0);
}

#[test]
fn a_click_shows_the_photo_and_ctrl_click_selects_it() {
    let mut rig = Rig::new(4, false);
    let snapshot = rig.snapshot(0.0);

    let show = filmstrip::action(&click(2, false), None, &snapshot).expect("a cell");
    filmstrip::apply(&mut rig.env.vm, &show);
    rig.env.settle();
    assert_eq!(rig.env.vm.catalog().current_index(), 2);
    assert!(rig.env.vm.is_action_target(&rig.paths[2], snapshot.folder));
    assert!(!rig.env.vm.is_action_target(&rig.paths[1], snapshot.folder));
    assert!(!rig.env.vm.is_action_target(&rig.paths[2], snapshot.folder - 1));

    let select = filmstrip::action(&click(1, true), None, &snapshot).expect("a cell");
    filmstrip::apply(&mut rig.env.vm, &select);
    assert_eq!(rig.env.vm.selected_photos(), rig.paths[1..3]);
    assert_eq!(rig.env.vm.catalog().current_index(), 2, "selecting moves nowhere");
    let shown = rig.snapshot(0.0);
    assert!(shown.cells[1].selected && shown.cells[2].selected);
    assert!(shown.header.contains("2 photos selected"), "{}", shown.header);
}

#[test]
fn a_right_click_names_its_own_photo_and_a_stale_folder_does_nothing() {
    let mut rig = Rig::new(4, false);
    let snapshot = rig.snapshot(0.0);
    let right = Outcome::Context {
        id: WidgetId {
            owner: PanelKind::Filmstrip.owner(),
            index: 1,
        },
        at: PointD::default(),
    };

    let action = filmstrip::action(&right, None, &snapshot).expect("a cell");
    assert_eq!(
        action,
        Action::Menu {
            path: rig.paths[1].clone(),
            folder: snapshot.folder,
        }
    );
    let stale = Action::Menu {
        path: rig.paths[1].clone(),
        folder: snapshot.folder - 1,
    };
    filmstrip::apply(&mut rig.env.vm, &stale);
    assert_eq!(rig.env.vm.catalog().current_index(), 0);
    assert_eq!(filmstrip::action(&click(9, false), None, &snapshot), None);
}

#[test]
fn the_strip_follows_the_current_photo_and_keeps_a_scroll_of_the_user() {
    let mut rig = Rig::new(12, false);
    let mut ui = PanelUi::default();
    let mut followed = None;
    filmstrip::follow(&mut followed, &mut ui, &rig.env.vm, cells());
    assert_eq!(ui.scroll(GROUP_FILM), 0.0);

    rig.env.vm.last();
    rig.env.settle();
    filmstrip::follow(&mut followed, &mut ui, &rig.env.vm, cells());
    assert_eq!(ui.scroll(GROUP_FILM), 12.0 * 92.0 - 200.0);

    assert!(ui.scroll_by(GROUP_FILM, -500.0));
    filmstrip::follow(&mut followed, &mut ui, &rig.env.vm, cells());
    assert_eq!(ui.scroll(GROUP_FILM), 12.0 * 92.0 - 200.0 - 500.0);
}

#[test]
fn without_cells_no_loader_is_made() {
    let mut rig = Rig::new(3, false);
    rig.env.vm.want_thumbnails(Vec::new(), Vec::new());
    assert_eq!(rig.made.load(Ordering::SeqCst), 0);
    assert_eq!(rig.workers.pending(), 0);

    // Classic shows no panel, so it has no cells to ask for.
    rig.env.vm.switch_layout();
    let info = rig.env.vm.workspace_frame_info();
    let layout = pr_app::workspace::layout::compute(
        pr_app::input::primitives::SizeD {
            width: 1024.0,
            height: 720.0,
        },
        1.0,
        &info.chrome,
    );
    assert!(panels::visible(&info.chrome, &layout).is_empty());
}

#[test]
fn the_cells_get_their_pictures_and_a_forgotten_one_is_loaded_again() {
    let mut rig = Rig::new(3, false);
    rig.want();
    rig.drain();

    let snapshot = rig.snapshot(0.0);
    assert!(snapshot.cells.iter().all(|cell| cell.pixels.is_some()));
    assert_eq!(rig.made.load(Ordering::SeqCst), 1);
    let loads = rig.source.loads.lock().unwrap().len();
    rig.want();
    rig.drain();
    assert_eq!(rig.source.loads.lock().unwrap().len(), loads, "cached");
}

#[test]
fn a_transient_failure_is_retried_a_bounded_number_of_times() {
    let mut rig = Rig::new(1, true);
    rig.want();
    rig.drain();

    let full = rig
        .source
        .loads
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, effort)| *effort == Effort::Full)
        .count();
    assert_eq!(full, 1 + usize::from(pr_app::viewmodels::main::LATER_RETRIES));
}

#[test]
fn a_transient_failure_of_a_new_list_is_retried_although_an_older_wait_still_runs() {
    let mut rig = Rig::new(2, true);
    let cell = |rig: &Rig, index: usize| {
        vec![ThumbRequest {
            path: rig.paths[index].clone(),
            stat: None,
        }]
    };
    // The first list fails; its wait is started and not run yet.
    let first = cell(&rig, 0);
    rig.env.vm.want_thumbnails(first, Vec::new());
    rig.workers.run_all();
    rig.env.pump();
    // The list moves and the new one fails too, while that wait still runs.
    let second = cell(&rig, 1);
    rig.env.vm.want_thumbnails(second, Vec::new());
    rig.workers.run_all();
    rig.env.pump();
    rig.drain();

    let full = rig
        .source
        .loads
        .lock()
        .unwrap()
        .iter()
        .filter(|(name, effort)| name == "01.jpg" && *effort == Effort::Full)
        .count();
    assert_eq!(full, 1 + usize::from(pr_app::viewmodels::main::LATER_RETRIES));
}

#[test]
fn no_thumbnail_is_loaded_before_the_current_photo_is_on_screen() {
    let mut rig = Rig::new(4, false);
    let show = filmstrip::action(&click(2, false), None, &rig.snapshot(0.0)).expect("a cell");
    filmstrip::apply(&mut rig.env.vm, &show);
    assert_eq!(rig.env.vm.catalog().current_index(), 2);

    rig.want();
    rig.workers.run_all();
    assert!(
        rig.source.loads.lock().unwrap().is_empty(),
        "the photo is still loading"
    );

    rig.env.settle();
    rig.want();
    rig.drain();
    assert!(!rig.source.loads.lock().unwrap().is_empty());
}

#[test]
fn a_read_ahead_thumbnail_is_kept_without_a_refresh() {
    let mut rig = Rig::new(2, false);
    let (visible, ahead) = (rig.cell(0), rig.cell(1));
    rig.env.vm.want_thumbnails(vec![visible], vec![ahead]);

    let changes = rig.answers();

    assert_eq!(changes.len(), 2);
    assert!(changes[0].is_only_thumbnails(), "the cell on screen");
    assert_eq!(changes[1], ChangeSet::default(), "the read-ahead");
    assert!(rig.env.vm.thumbnail_of(&rig.paths[1]).is_some());
}

#[test]
fn a_read_ahead_that_comes_on_screen_before_its_answer_refreshes() {
    let mut rig = Rig::new(2, false);
    let (first, second) = (rig.cell(0), rig.cell(1));
    rig.env.vm.want_thumbnails(vec![first.clone()], vec![second.clone()]);
    rig.workers.run_all();
    rig.env.vm.want_thumbnails(vec![first, second], Vec::new());

    let changes = rig.take_answers();

    assert_eq!(changes.len(), 2);
    assert!(changes.iter().all(ChangeSet::is_only_thumbnails));
    assert_eq!(rig.source.loads.lock().unwrap().len(), 2, "no second read");
}

#[test]
fn a_full_thumbnail_cache_does_not_keep_the_read_ahead_loading() {
    // Room for two of the 4 x 4 pictures, four cells listed.
    let mut rig = Rig::with_budget(4, false, 128);
    let visible = vec![rig.cell(0)];
    let ahead = vec![rig.cell(1), rig.cell(2), rig.cell(3)];
    rig.env.vm.want_thumbnails(visible.clone(), ahead.clone());
    // As the shell does: an arrived thumbnail lists the cells again.
    let rounds = |rig: &mut Rig| {
        for _ in 0..8 {
            if rig.answers().iter().any(|change| change.thumbnails) {
                rig.env.vm.want_thumbnails(visible.clone(), ahead.clone());
            }
        }
        rig.source.loads.lock().unwrap().len()
    };

    let settled = rounds(&mut rig);

    assert!(settled > 4, "nothing was evicted");
    assert_eq!(rounds(&mut rig), settled);
    assert!(rig.env.vm.thumbnail_of(&rig.paths[0]).is_some(), "the cell on screen");
}

#[test]
fn a_read_ahead_does_not_evict_the_cells_on_screen() {
    // Room for two of the 4 x 4 pictures, both taken by the cells on screen.
    let mut rig = Rig::with_budget(3, false, 128);
    let visible = vec![rig.cell(0), rig.cell(1)];
    let ahead = vec![rig.cell(2)];
    rig.env.vm.want_thumbnails(visible, ahead);

    rig.answers();

    assert_eq!(rig.source.loads.lock().unwrap().len(), 3);
    assert!(rig.env.vm.thumbnail_of(&rig.paths[0]).is_some());
    assert!(rig.env.vm.thumbnail_of(&rig.paths[1]).is_some());
    assert!(rig.env.vm.thumbnail_of(&rig.paths[2]).is_none());
}
