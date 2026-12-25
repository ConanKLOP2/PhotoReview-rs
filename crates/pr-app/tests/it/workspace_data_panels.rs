//! The histogram and folder panels of the workspace (`docs/WORKSPACE-PLAN.md`, W12 and W13). Rust-only, no C#
//! counterpart. Fake decoder and edit source over temporary folders; the jobs run when the test says so.

use crate::support;

use std::sync::Arc;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::input::shortcut_router::WorkspaceKeys;
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::builder::{Built, GROUP_LEFT, HEADER_INDEX, PanelBuilder, PanelUi};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{WorkspaceModule, WorkspaceView, compute};
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot, folders, histogram};
use pr_app::workspace::scene::{ItemKind, WidgetId};
use pr_app::workspace::snapshot::{PanelCache, compose};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{
    DecodeRequest, DecodedImage, DecodedImageOptions, DecodedImageView, ImageInfo, PlatformImage,
};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::ToneRecipe;
use pr_imaging::develop::render::LookError;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use support::main_env::{EnvOptions, MainEnv, RecordingOwnership};

const HISTOGRAM_JOB: &str = "PhotoReviewRs.Histogram";
const FOLDERS_JOB: &str = "PhotoReviewRs.Folders";

/// The red of `a.jpg`, of `b.jpg` and of an edited photo.
const RED_A: u8 = 10;
const RED_B: u8 = 20;
const RED_EDITED: u8 = 200;

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}

/// A 4 x 4 picture of one red value.
fn picture(red: u8) -> PlatformImage {
    let mut buffer = PixelBuffer::allocate(4, 4, PixelLayout::Bgr32).unwrap();
    for pixel in buffer.bytes_mut().unwrap().chunks_exact_mut(4) {
        pixel.copy_from_slice(&[0, 0, red, 255]);
    }
    PlatformImage::Pixels(Arc::new(buffer))
}

/// Pictures with pixels, their red by the file name.
#[derive(Debug, Default)]
struct PixelsDecoder {
    /// A file name that cannot be decoded.
    unreadable: Option<&'static str>,
}

impl ImageDecoder for PixelsDecoder {
    fn decode(&self, request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        let name = MainEnv::leaf(&request.path.to_string_lossy());
        if self.unreadable == Some(name.as_str()) {
            return Err(DecodeError::InvalidData {
                message: "unreadable".to_owned(),
            });
        }
        let red = if name == "b.jpg" { RED_B } else { RED_A };
        let image = DecodedImage::new(picture(red), 4, 4, 64, DecodedImageOptions::default()).unwrap();
        Ok(Arc::new(image))
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Ok(ImageInfo::new(4, 4))
    }
}

/// Every photo has an exposure edit.
struct Edited;

impl EditSource for Edited {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Edit(EditLook {
            tone: ToneRecipe {
                exposure: 50,
                ..ToneRecipe::default()
            },
            ..EditLook::default()
        })
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: EditRecipe {
                exposure: 50,
                ..EditRecipe::default()
            },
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

fn settle(env: &mut MainEnv) {
    env.settle();
    env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
}

fn workspace(decoder: PixelsDecoder, edits: bool) -> MainEnv {
    let mut env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(decoder),
        ..EnvOptions::default()
    });
    if edits {
        let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, _: &EditLook, _: RenderScale, _: &CancelToken| {
            Ok::<_, LookError>(Some(picture(RED_EDITED)))
        });
        env.vm.set_develop(Arc::new(Edited), renderer);
    }
    env.vm.set_workspace_store(
        Arc::new(NoStore),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    env
}

/// `a.jpg` and `b.jpg`, `a.jpg` on screen.
fn photos(decoder: PixelsDecoder, edits: bool) -> MainEnv {
    let mut env = workspace(decoder, edits);
    let (folder, _) = env.images("album", &["a.jpg", "b.jpg"]);
    env.open(&folder);
    settle(&mut env);
    env
}

fn plain() -> MainEnv {
    photos(PixelsDecoder::default(), false)
}

fn curves(env: &MainEnv) -> histogram::Snapshot {
    histogram::read(&env.vm, &ShellSnapshot::default())
}

/// The bin of the highest red value of the shown curves.
fn red_bin(env: &MainEnv) -> Option<usize> {
    let bins = curves(env).bins?;
    (0..256).find(|&bin| bins.red[bin] >= 1.0)
}

/// Asks for the histogram and runs its job.
fn histogram_of_screen(env: &mut MainEnv) {
    env.vm.want_panels(&[PanelKind::Histogram]);
    settle(env);
}

fn built(env: &MainEnv, kind: PanelKind) -> Built {
    let snapshot = panels::read(kind, &env.vm, &ShellSnapshot::default());
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 250.0,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(kind.owner(), area, "en");
    panels::build(&snapshot, &mut builder);
    builder.finish(false)
}

#[test]
fn histogram_is_of_the_photo_on_screen() {
    let mut env = plain();

    histogram_of_screen(&mut env);

    assert_eq!(red_bin(&env), Some(usize::from(RED_A)));
    let kinds: Vec<ItemKind> = built(&env, PanelKind::Histogram)
        .items
        .into_iter()
        .map(|item| item.kind)
        .collect();
    assert!(matches!(
        kinds[..],
        [
            ItemKind::Header { .. },
            ItemKind::Histogram { .. },
            ItemKind::Label { .. }
        ]
    ));
}

#[test]
fn asking_for_the_histogram_again_changes_nothing_and_starts_no_job() {
    let mut env = plain();
    histogram_of_screen(&mut env);

    assert!(env.vm.want_panels(&[PanelKind::Histogram]).is_empty());

    assert_eq!(env.runner.count_of(HISTOGRAM_JOB), 0);
}

#[test]
fn next_photo_never_shows_the_previous_curves() {
    let mut env = plain();
    histogram_of_screen(&mut env);

    env.vm.next();
    env.vm.want_panels(&[PanelKind::Histogram]);
    let waiting = curves(&env);
    assert!(waiting.shown && waiting.bins.is_none());

    settle(&mut env);
    histogram_of_screen(&mut env);
    assert_eq!(red_bin(&env), Some(usize::from(RED_B)));
}

#[test]
fn histogram_includes_the_edit_and_keeps_it_until_the_unedited_one_is_ready() {
    let mut env = photos(PixelsDecoder::default(), true);
    histogram_of_screen(&mut env);
    assert_eq!(red_bin(&env), Some(usize::from(RED_EDITED)));

    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);
    histogram_of_screen(&mut env);
    env.vm.set_before_after(true);
    settle(&mut env);
    env.vm.want_panels(&[PanelKind::Histogram]);
    assert_eq!(red_bin(&env), Some(usize::from(RED_EDITED)), "the job has not run");

    settle(&mut env);
    assert_eq!(red_bin(&env), Some(usize::from(RED_A)));
}

#[test]
fn no_histogram_in_compare_survey_or_grid() {
    let mut env = plain();
    for view in [WorkspaceView::Compare, WorkspaceView::Survey, WorkspaceView::Grid] {
        env.vm.show_view(WorkspaceView::Loupe);
        settle(&mut env);
        histogram_of_screen(&mut env);
        assert!(curves(&env).shown);

        env.vm.show_view(view);
        settle(&mut env);
        env.vm.want_panels(&[PanelKind::Histogram]);

        assert_eq!(curves(&env), histogram::Snapshot::default(), "{view:?}");
        assert_eq!(env.runner.count_of(HISTOGRAM_JOB), 0, "{view:?}");
        assert!(built(&env, PanelKind::Histogram).items.is_empty(), "{view:?}");
    }
}

#[test]
fn a_closed_histogram_panel_drops_the_curves_and_classic_starts_no_job() {
    let mut env = plain();
    histogram_of_screen(&mut env);

    env.vm.want_panels(&[]);
    assert_eq!(curves(&env), histogram::Snapshot::default());

    env.vm.switch_layout();
    settle(&mut env);
    let info = env.vm.workspace_frame_info();
    let client = SizeD {
        width: 1024.0,
        height: 720.0,
    };
    let visible = panels::visible(&info.chrome, &compute(client, 1.0, &info.chrome));
    assert!(env.vm.want_panels(&visible).is_empty());
    assert_eq!(env.runner.count_of(HISTOGRAM_JOB), 0);
}

#[test]
fn a_late_histogram_after_the_panel_closed_is_ignored() {
    let mut env = plain();
    env.vm.want_panels(&[PanelKind::Histogram]);
    assert!(env.runner.run_tagged(HISTOGRAM_JOB));

    env.vm.want_panels(&[]);
    env.pump();

    assert_eq!(curves(&env), histogram::Snapshot::default());
}

#[test]
fn an_unreadable_photo_has_no_curves() {
    let mut env = photos(
        PixelsDecoder {
            unreadable: Some("b.jpg"),
        },
        false,
    );
    histogram_of_screen(&mut env);

    env.vm.next();
    settle(&mut env);
    histogram_of_screen(&mut env);

    assert!(curves(&env).bins.is_none());
}

/// The siblings `a`, `b` and `c`; `b` is open.
fn siblings() -> (MainEnv, [String; 3]) {
    let mut env = workspace(PixelsDecoder::default(), false);
    let folders = ["a", "b", "c"].map(|name| env.images(name, &["a.jpg"]).0);
    env.open(&folders[1]);
    settle(&mut env);
    (env, folders)
}

fn listed(env: &MainEnv) -> folders::Snapshot {
    folders::read(&env.vm, &ShellSnapshot::default())
}

fn marked(snapshot: &folders::Snapshot) -> Vec<&str> {
    snapshot
        .rows
        .iter()
        .filter(|row| row.current)
        .map(|row| row.name.as_str())
        .collect()
}

fn list_folders_of_screen(env: &mut MainEnv) {
    env.vm.want_panels(&[PanelKind::Folders]);
    settle(env);
}

/// The item index of the row of the folder `name`.
fn row(env: &MainEnv, name: &str) -> u32 {
    let snapshot = listed(env);
    let row = snapshot.rows.iter().find(|row| row.name == name).expect("the folder");
    folders::row_index(&row.path)
}

fn click(index: u32) -> Outcome {
    Outcome::Click {
        id: WidgetId {
            owner: PanelKind::Folders.owner(),
            index,
        },
        at: PointD::default(),
        ctrl: false,
        shift: false,
    }
}

#[test]
fn folders_list_the_siblings_and_mark_the_current_one() {
    let (mut env, _) = siblings();

    env.vm.want_panels(&[PanelKind::Folders]);
    assert!(listed(&env).listing);
    assert_eq!(built(&env, PanelKind::Folders).items.len(), 2, "header and label");

    settle(&mut env);
    let snapshot = listed(&env);
    let names: Vec<&str> = snapshot.rows.iter().map(|row| row.name.as_str()).collect();
    assert!(!snapshot.listing);
    assert_eq!(names, ["a", "b", "c"]);
    assert_eq!(marked(&snapshot), ["b"]);
    assert_eq!(built(&env, PanelKind::Folders).items.len(), 4, "header and three rows");
}

#[test]
fn a_click_on_a_folder_opens_it() {
    let (mut env, _) = siblings();
    list_folders_of_screen(&mut env);
    let snapshot = panels::read(PanelKind::Folders, &env.vm, &ShellSnapshot::default());

    let current = panels::action(&click(row(&env, "b")), None, &snapshot).expect("an action");
    assert!(panels::apply(&mut env.vm, &current).is_empty(), "the current folder");
    assert_eq!(env.runner.pending(), 0, "nothing is loaded again");
    assert!(panels::action(&click(HEADER_INDEX), None, &snapshot).is_none());
    let action = panels::action(&click(row(&env, "c")), None, &snapshot).expect("an action");
    panels::apply(&mut env.vm, &action);
    settle(&mut env);
    list_folders_of_screen(&mut env);

    assert_eq!(env.vm.shown_folder().map(MainEnv::leaf).as_deref(), Some("c"));
    assert_eq!(marked(&listed(&env)), ["c"]);
}

#[test]
fn a_click_on_the_current_folder_takes_back_a_folder_that_is_still_loading() {
    let (mut env, folders) = siblings();
    list_folders_of_screen(&mut env);
    let snapshot = panels::read(PanelKind::Folders, &env.vm, &ShellSnapshot::default());

    env.vm.open_folder(&folders[2], None).unwrap();
    let back = panels::action(&click(row(&env, "b")), None, &snapshot).expect("an action");
    panels::apply(&mut env.vm, &back);
    settle(&mut env);

    assert_eq!(env.vm.shown_folder().map(MainEnv::leaf).as_deref(), Some("b"));
}

#[test]
fn a_click_on_the_current_folder_takes_back_a_folder_still_being_negotiated() {
    let (mut env, folders) = siblings();
    list_folders_of_screen(&mut env);
    let snapshot = panels::read(PanelKind::Folders, &env.vm, &ShellSnapshot::default());
    env.vm.set_folder_ownership(Some(RecordingOwnership::new()));

    env.vm.open_folder(&folders[2], None).unwrap();
    let back = panels::action(&click(row(&env, "b")), None, &snapshot).expect("an action");
    panels::apply(&mut env.vm, &back);
    settle(&mut env);

    assert_eq!(env.vm.shown_folder().map(MainEnv::leaf).as_deref(), Some("b"));
}

#[test]
fn the_current_folder_is_scrolled_into_view_once() {
    let mut env = workspace(PixelsDecoder::default(), false);
    let names: Vec<String> = (0..40).map(|number| format!("f{number:02}")).collect();
    let paths: Vec<String> = names.iter().map(|name| env.images(name, &["a.jpg"]).0).collect();
    env.open(&paths[34]);
    settle(&mut env);
    list_folders_of_screen(&mut env);

    let client = SizeD {
        width: 1024.0,
        height: 400.0,
    };
    let info = env.vm.workspace_frame_info();
    let layout = compute(client, 1.0, &info.chrome);
    let mut cache = PanelCache::default();
    cache.refresh(
        &env.vm,
        &ShellSnapshot::default(),
        &panels::visible(&info.chrome, &layout),
    );
    let mut ui = PanelUi::default();
    let index = row(&env, "f34");
    let in_view = |ui: &mut PanelUi| {
        let composed = compose(&info, &cache, ui, client, 1.0, None);
        let id = WidgetId {
            owner: PanelKind::Folders.owner(),
            index,
        };
        let (item, clip) = composed.scene.items().find(|(item, _)| item.id == id).expect("the row");
        let clip = clip.expect("clipped");
        item.rect.y >= clip.y && item.rect.bottom() <= clip.bottom()
    };

    assert!(in_view(&mut ui));
    assert!(ui.scroll_by(GROUP_LEFT, -10_000.0));
    assert!(!in_view(&mut ui), "the user's scrolling stays");
}

#[test]
fn a_folder_change_during_listing_marks_the_new_folder() {
    let (mut env, folders) = siblings();
    env.vm.want_panels(&[PanelKind::Folders]);

    env.vm.open_folder(&folders[2], None).unwrap();
    env.settle_holding("folder c", &[FOLDERS_JOB], |env| {
        env.vm.shown_folder().map(MainEnv::leaf).as_deref() == Some("c")
    });
    env.vm.want_panels(&[PanelKind::Folders]);
    assert!(listed(&env).rows.is_empty());

    settle(&mut env);
    assert_eq!(marked(&listed(&env)), ["c"]);
}

#[test]
fn a_closed_folder_panel_lists_nothing_and_asking_again_reads_nothing() {
    let (mut env, _) = siblings();
    list_folders_of_screen(&mut env);
    assert!(env.vm.want_panels(&[PanelKind::Folders]).is_empty());
    assert_eq!(env.runner.count_of(FOLDERS_JOB), 0);

    env.vm.want_panels(&[]);
    assert_eq!(listed(&env), folders::Snapshot::default());
    assert_eq!(env.runner.count_of(FOLDERS_JOB), 0);
    assert!(built(&env, PanelKind::Folders).items.is_empty());
}

#[test]
fn the_columns_with_data_do_not_overlap() {
    let mut env = workspace(PixelsDecoder::default(), false);
    let long = "very-long-name-".repeat(5);
    env.images(&long, &["a.jpg"]);
    let (folder, _) = env.images("b", &["a.jpg"]);
    env.open(&folder);
    settle(&mut env);
    env.vm.want_panels(&[PanelKind::Histogram, PanelKind::Folders]);
    settle(&mut env);

    let client = SizeD {
        width: 1024.0,
        height: 720.0,
    };
    let mut info = env.vm.workspace_frame_info();
    let layout = compute(client, 1.0, &info.chrome);
    let mut cache = PanelCache::default();
    cache.refresh(
        &env.vm,
        &ShellSnapshot::default(),
        &panels::visible(&info.chrome, &layout),
    );
    assert!(matches!(
        cache.get(PanelKind::Histogram),
        Some(PanelSnapshot::Histogram(_))
    ));
    for language in ["en", "vi"] {
        info.language = language.to_owned();
        let composed = compose(&info, &cache, &mut PanelUi::default(), client, 1.0, None);
        for kind in [PanelKind::Histogram, PanelKind::Folders] {
            let items: Vec<RectD> = composed
                .scene
                .items()
                .filter(|(item, _)| item.id.owner == kind.owner())
                .map(|(item, _)| item.rect)
                .collect();
            assert!(items.len() > 2, "{kind:?}");
            for (at, a) in items.iter().enumerate() {
                let inside = [layout.left, layout.right]
                    .into_iter()
                    .flatten()
                    .any(|column| a.x >= column.x - 1e-9 && a.right() <= column.right() + 1e-9);
                assert!(inside, "{kind:?} {a:?}");
                for b in &items[at + 1..] {
                    let apart = a.right() <= b.x + 1e-9
                        || b.right() <= a.x + 1e-9
                        || a.bottom() <= b.y + 1e-9
                        || b.bottom() <= a.y + 1e-9;
                    assert!(apart, "{a:?} and {b:?}");
                }
            }
        }
    }
}

#[test]
fn a_press_on_a_folder_is_not_released_on_the_row_that_took_its_place() {
    let (mut env, _) = siblings();
    list_folders_of_screen(&mut env);
    let held = row(&env, "c");
    let mut snapshot = listed(&env);
    snapshot.rows.retain(|row| row.name != "c");
    snapshot.rows.insert(0, snapshot.rows[0].clone());

    assert!(
        folders::action(&click(held), None, &snapshot).is_none(),
        "the folder is gone"
    );
    let twice = folders::row_index(&snapshot.rows[0].path);
    assert!(
        folders::action(&click(twice), None, &snapshot).is_none(),
        "two rows with one index"
    );
}

#[test]
fn a_closed_section_starts_no_worker() {
    let mut ui = PanelUi::default();
    let visible = [PanelKind::Folders, PanelKind::Histogram];
    assert_eq!(ui.open_panels(&visible), visible);

    ui.toggle(PanelKind::Folders);
    assert_eq!(ui.open_panels(&visible), [PanelKind::Histogram]);
}

#[test]
fn develop_wished_for_a_photo_that_cannot_be_read_is_dropped_and_keeps_the_error() {
    let mut env = photos(
        PixelsDecoder {
            unreadable: Some("b.jpg"),
        },
        true,
    );

    env.vm.next();
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);

    assert_eq!(env.vm.current_index(), 1);
    assert!(!env.vm.is_edit_mode());
    assert!(env.vm.presenter().status_is_error());
    assert_eq!(env.vm.workspace_keys(), WorkspaceKeys::Loupe, "the wish is gone");
    env.vm.previous();
    settle(&mut env);
    assert!(!env.vm.is_edit_mode(), "not entered later");
}
