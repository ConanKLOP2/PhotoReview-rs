//! The grid of the second window without a window: what it lays out and asks for, its scroll, its clicks and its badges.
//! Rust-only, no C# counterpart.

use crate::support;

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditSource, render_platform_image};
use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::coordinators::thumbnail_loader::{
    Effort, Loaded, Thumb, ThumbOrigin, ThumbRequest, ThumbnailLoader, ThumbnailSource,
};
use pr_app::input::feature_keys::FeatureKey;
use pr_app::input::primitives::{PointD, SizeD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::viewmodels::main::{ChangeSet, MainViewModel, SecondScreenStore, WorkspaceStore, second_grid_hit};
use pr_app::workspace::layout::{WorkspaceModule, WorkspaceView};
use pr_app::workspace::panels::grid::Snapshot;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::library::meta::{ExifMeta, FlagValue, Stars, XmpMeta};
use pr_core::metadata::{LabelNames, Replaced, XmpChange};
use pr_core::settings::second_screen::SecondScreenSettings;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use support::main_env::{MainEnv, ManualRunner};

/// Two columns of the default 180 DIP cells, a margin of 20 at each side and a little more than two rows.
const AREA: SizeD = SizeD {
    width: 400.0,
    height: 400.0,
};

struct NoSettings;

impl SecondScreenStore for NoSettings {
    fn load(&self) -> SecondScreenSettings {
        SecondScreenSettings::default()
    }

    fn save(&self, _value: &SecondScreenSettings) -> io::Result<()> {
        Ok(())
    }
}

struct NoWorkspaceFile;

impl WorkspaceStore for NoWorkspaceFile {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

struct NoEdits;

impl EditSource for NoEdits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: EditRecipe::default(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

/// Five stars on every photo.
struct FiveStars;

impl MetadataSource for FiveStars {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, _photo: &str, _names: &LabelNames) -> XmpMeta {
        XmpMeta {
            rating: Stars::from_value(5),
            flag: FlagValue::Unflagged,
            label: None,
            ..Default::default()
        }
    }
}

struct IdleGate;

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

struct NoWrites;

impl MetadataWriter for NoWrites {
    fn write(
        &self,
        _photo: &str,
        _change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        Ok(Replaced::Nothing)
    }
}

/// `env` with `count` photos open and the second window in Grid mode.
fn grid_of(mut env: MainEnv, count: usize) -> (MainEnv, Vec<String>) {
    env.vm.set_second_screen_store(Arc::new(NoSettings));
    env.vm.start_second_screen();
    env.settle();
    let names: Vec<String> = (0..count).map(|i| format!("{i:02}.jpg")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let (folder, _) = env.images("second_grid", &names);
    env.open(&folder);
    env.vm
        .apply_feature_command(ReviewCommand::feature(FeatureKey::SecondToggle));
    env.vm.apply_feature("Feature.SecondScreen.Mode.Grid");
    env.settle();
    let paths = (0..env.vm.catalog().count())
        .map(|i| env.vm.catalog().path_at(i).to_owned())
        .collect();
    (env, paths)
}

fn workspace_env() -> MainEnv {
    let mut env = MainEnv::new();
    env.vm.set_workspace_store(
        Arc::new(NoWorkspaceFile),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    env.vm.set_develop(Arc::new(NoEdits), Arc::new(render_platform_image));
    env
}

fn indices(snapshot: &Snapshot) -> Vec<u32> {
    snapshot.cells.iter().map(|cell| cell.index).collect()
}

fn top_of(snapshot: &Snapshot, index: u32) -> Option<f64> {
    snapshot
        .cells
        .iter()
        .find(|cell| cell.index == index)
        .map(|cell| cell.rect.y)
}

#[test]
fn only_the_cells_on_screen_are_built_with_the_current_photo_marked() {
    let (mut env, paths) = grid_of(MainEnv::new(), 12);

    let snapshot = env.vm.second_grid_layout(AREA);

    assert_eq!(indices(&snapshot), [0, 1, 2, 3, 4, 5]);
    assert!(snapshot.cells[0].current);
    assert!(!snapshot.cells[1].current);
    let ahead: Vec<&str> = snapshot.ahead.iter().map(|request| request.path.as_str()).collect();
    assert_eq!(ahead, paths[6..12].iter().map(String::as_str).collect::<Vec<_>>());
}

#[test]
fn a_new_current_photo_is_revealed_and_the_wheel_scrolls_within_the_list() {
    let (mut env, _) = grid_of(MainEnv::new(), 12);
    env.vm.second_grid_layout(AREA);

    env.vm.last();
    env.settle();
    let snapshot = env.vm.second_grid_layout(AREA);
    assert_eq!(top_of(&snapshot, 11), Some(220.0));

    // A scroll by the user stays while the photo does.
    assert!(env.vm.second_grid_wheel(120).features);
    let snapshot = env.vm.second_grid_layout(AREA);
    assert_eq!(top_of(&snapshot, 11), Some(268.0));

    env.vm.second_grid_wheel(-1200);
    let snapshot = env.vm.second_grid_layout(AREA);
    assert_eq!(top_of(&snapshot, 11), Some(220.0), "stops at the end");

    env.vm.second_grid_wheel(12_000);
    let snapshot = env.vm.second_grid_layout(AREA);
    assert_eq!(top_of(&snapshot, 0), Some(0.0), "stops at the start");
}

#[test]
fn a_click_in_classic_shows_the_photo_and_a_stale_folder_does_nothing() {
    let (mut env, paths) = grid_of(MainEnv::new(), 5);
    let snapshot = env.vm.second_grid_layout(AREA);

    let cell = second_grid_hit(&snapshot, PointD { x: 290.0, y: 270.0 }).expect("the fourth cell");
    assert_eq!(cell.path, paths[3]);
    let margin = PointD { x: 10.0, y: 10.0 };
    assert!(second_grid_hit(&snapshot, margin).is_none());

    let stale = env.vm.second_grid_click(&paths[3], snapshot.folder - 1, false, false);
    assert!(stale.is_empty());
    assert_eq!(env.vm.catalog().current_index(), 0);

    env.vm.second_grid_click(&paths[3], snapshot.folder, false, false);
    env.settle();
    assert_eq!(env.vm.catalog().current_index(), 3);

    // Classic has no selection: Ctrl is a plain click.
    env.vm.second_grid_click(&paths[1], snapshot.folder, true, false);
    env.settle();
    assert_eq!(env.vm.catalog().current_index(), 1);
    assert_eq!(env.vm.selected_count(), 0);
}

#[test]
fn ctrl_click_selects_in_the_library_and_shows_the_photo_in_develop() {
    let (mut env, paths) = grid_of(workspace_env(), 4);
    env.vm.show_view(WorkspaceView::Grid);
    env.settle();
    let folder = env.vm.folder_load_epoch();

    env.vm.second_grid_click(&paths[2], folder, true, false);
    env.settle();
    assert_eq!(env.vm.selected_photos(), [paths[0].clone(), paths[2].clone()]);
    assert_eq!(env.vm.catalog().current_index(), 0);
    let snapshot = env.vm.second_grid_layout(AREA);
    assert!(snapshot.cells[2].selected);

    env.vm.show_module(WorkspaceModule::Develop);
    env.settle();
    env.vm.second_grid_click(&paths[1], folder, true, false);
    env.settle();
    assert_eq!(env.vm.catalog().current_index(), 1);
    assert_eq!(env.vm.selected_count(), 0);
}

#[test]
fn outside_grid_mode_nothing_is_laid_out() {
    let (mut env, _) = grid_of(MainEnv::new(), 3);
    assert_eq!(env.vm.second_grid_layout(AREA).cells.len(), 3);

    env.vm.apply_feature("Feature.SecondScreen.Mode.Loupe");
    env.settle();

    assert_eq!(env.vm.second_grid_layout(AREA), Snapshot::default());
}

/// A small picture for every load, noted by file name.
#[derive(Default)]
struct Pictures {
    loads: Mutex<Vec<String>>,
}

impl ThumbnailSource for Pictures {
    fn load(&self, request: &ThumbRequest, _effort: Effort, _cancel: &CancelToken) -> Loaded {
        self.loads.lock().unwrap().push(MainEnv::leaf(&request.path));
        Loaded::Thumb(Thumb {
            pixels: Arc::new(PixelBuffer::allocate(4, 4, PixelLayout::Bgr32).unwrap()),
            stat: request.stat,
            origin: ThumbOrigin::Preview,
        })
    }
}

/// The files loaded when the grid is left by `leave` before any worker ran, with the first photo wanted by the main
/// window.
fn loads_after_leaving(leave: fn(&mut MainViewModel) -> ChangeSet) -> Vec<String> {
    let mut env = MainEnv::new();
    let source = Arc::new(Pictures::default());
    let workers = ManualRunner::new();
    let (load_from, run_on) = (Arc::clone(&source), Arc::clone(&workers));
    env.vm.set_thumbnails(Box::new(move |report| {
        ThumbnailLoader::new(load_from, Arc::new(IdleGate), run_on, 1 << 20, report).ok()
    }));
    env.vm.set_thumbnail_delay(Arc::new(|_: Duration| {}));
    let (mut env, paths) = grid_of(env, 3);
    let main = ThumbRequest {
        path: paths[0].clone(),
        stat: None,
    };
    env.vm.want_thumbnails(vec![main], Vec::new());
    assert_eq!(env.vm.second_grid_layout(AREA).cells.len(), 3);

    leave(&mut env.vm);
    env.settle();
    workers.run_all();

    source.loads.lock().unwrap().clone()
}

#[test]
fn another_mode_leaves_only_the_thumbnails_of_the_main_window_wanted() {
    let loads = loads_after_leaving(|vm| vm.apply_feature("Feature.SecondScreen.Mode.Loupe"));
    assert_eq!(loads, ["00.jpg"]);
}

#[test]
fn a_closed_window_leaves_only_the_thumbnails_of_the_main_window_wanted() {
    let loads = loads_after_leaving(MainViewModel::second_screen_closed_by_user);
    assert_eq!(loads, ["00.jpg"]);
}

#[test]
fn the_badges_of_the_cells_are_read_in_classic() {
    let mut env = MainEnv::new();
    env.vm.set_metadata_index(Arc::new(FiveStars), Arc::new(IdleGate));
    env.vm.set_metadata_writer(Arc::new(NoWrites), true);
    env.vm.set_thumbnails(Box::new(|_| None));
    env.vm.set_thumbnail_delay(Arc::new(|_: Duration| {}));
    let (mut env, paths) = grid_of(env, 6);
    assert_eq!(env.vm.photo_badge(&paths[5]).stars, 0, "not read yet");

    env.vm.second_grid_layout(AREA);
    let changes = env.settle();

    assert_eq!(env.vm.photo_badge(&paths[5]).stars, 5);
    assert!(changes.features, "the second window hears of them");
}
