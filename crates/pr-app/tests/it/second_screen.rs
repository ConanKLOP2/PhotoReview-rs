//! The second screen without a window: placement, followed zoom, what it shows, its keys and its settings. Rust-only,
//! no C# counterpart.

use crate::support;

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use pr_app::input::feature_keys::FeatureKey;
use pr_app::input::primitives::{RectD, SizeD};
use pr_app::input::review_command::{ReviewCommand, ReviewCommandType};
use pr_app::menus::model::MenuItemModel;
use pr_app::viewmodels::main::{SecondKeyPolicy, SecondScreenContent, SecondScreenStore};
use pr_app::windowing::monitor_layout::ScreenRect;
use pr_app::windowing::second_screen::{MainView, MonitorDesc, Placement, follow_view, next_monitor, plan};
use pr_core::settings::second_screen::{SavedMonitor, SecondScreenMode, SecondScreenSettings};
use pr_imaging::decode_types::{DecodeRequest, DecodedImageView, ImageInfo};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::{SizedDecoder, lock};

// ---- placement ------------------------------------------------------------------------------------------------------

const LAPTOP: ScreenRect = ScreenRect::new(0, 0, 1920, 1080);
const LAPTOP_WORK: ScreenRect = ScreenRect::new(0, 0, 1920, 1040);
const LAPTOP_CENTRE: ScreenRect = ScreenRect::new(384, 208, 1536, 832);
/// Portrait, left of and above the primary one, as with a different scale.
const TALL: ScreenRect = ScreenRect::new(-1080, -200, 0, 1720);
const TALL_WORK: ScreenRect = ScreenRect::new(-1080, -200, 0, 1680);
const TALL_CENTRE: ScreenRect = ScreenRect::new(-864, 176, -216, 1304);

fn monitor(path: &str, device: &str, rect: ScreenRect, work: ScreenRect) -> MonitorDesc {
    MonitorDesc {
        interface_path: path.to_owned(),
        device_name: device.to_owned(),
        rect,
        work,
        primary: rect.left == 0,
    }
}

fn laptop() -> MonitorDesc {
    monitor("path-laptop", "DISPLAY1", LAPTOP, LAPTOP_WORK)
}

fn tall() -> MonitorDesc {
    monitor("path-tall", "DISPLAY2", TALL, TALL_WORK)
}

fn chosen(path: &str, device: &str) -> SecondScreenSettings {
    SecondScreenSettings {
        monitor: Some(SavedMonitor {
            interface_path: path.to_owned(),
            device_name: device.to_owned(),
        }),
        ..SecondScreenSettings::default()
    }
}

fn placed(monitor: usize, rect: ScreenRect, full_screen: bool, fell_back: bool) -> Option<Placement> {
    Some(Placement {
        monitor,
        rect,
        full_screen,
        fell_back,
    })
}

#[test]
fn the_first_window_takes_the_other_monitor_or_a_part_of_the_only_one() {
    let nothing = SecondScreenSettings::default();
    let both = [laptop(), tall()];
    assert_eq!(plan(&nothing, &both, 0), placed(1, TALL, true, false));
    assert_eq!(plan(&nothing, &both, 1), placed(0, LAPTOP, true, false));
    assert_eq!(plan(&nothing, &[laptop()], 0), placed(0, LAPTOP_CENTRE, false, false));
    assert_eq!(plan(&nothing, &[], 0), None);
    let windowed = SecondScreenSettings {
        full_screen: false,
        ..SecondScreenSettings::default()
    };
    assert_eq!(plan(&windowed, &both, 0), placed(1, TALL_CENTRE, false, false));
}

#[test]
fn the_saved_monitor_is_found_by_its_path_and_then_by_its_name() {
    let both = [laptop(), tall()];
    // Windows renumbered the display: the path still names it.
    assert_eq!(
        plan(&chosen("PATH-TALL", "DISPLAY1"), &both, 0),
        placed(1, TALL, true, false)
    );
    assert_eq!(
        plan(&chosen("another-path", "display2"), &both, 0),
        placed(1, TALL, true, false)
    );
}

#[test]
fn an_unplugged_monitor_gives_a_window_and_keeps_the_choice() {
    let saved = chosen("path-tall", "DISPLAY2");
    assert_eq!(plan(&saved, &[laptop()], 0), placed(0, LAPTOP_CENTRE, false, true));
    let other = monitor("path-other", "DISPLAY3", TALL, TALL_WORK);
    assert_eq!(plan(&saved, &[laptop(), other], 0), placed(1, TALL_CENTRE, false, true));
    // Plugged in again.
    assert_eq!(plan(&saved, &[laptop(), tall()], 0), placed(1, TALL, true, false));
}

#[test]
fn a_saved_window_is_moved_into_the_work_area() {
    let windowed = |window: [i32; 4]| SecondScreenSettings {
        full_screen: false,
        window: Some(window),
        ..chosen("path-tall", "DISPLAY2")
    };
    let both = [laptop(), tall()];
    assert_eq!(
        plan(&windowed([-2000, -500, -1500, 0]), &both, 0),
        placed(1, ScreenRect::new(-1080, -200, -580, 300), false, false)
    );
    assert_eq!(
        plan(&windowed([0, 0, 5000, 5000]), &both, 0),
        placed(1, TALL_WORK, false, false)
    );
    assert_eq!(
        plan(&windowed([-900, 0, -100, 600]), &both, 0),
        placed(1, ScreenRect::new(-900, 0, -100, 600), false, false)
    );
}

#[test]
fn the_next_monitor_goes_round() {
    assert_eq!(next_monitor(0, 3), 1);
    assert_eq!(next_monitor(2, 3), 0);
    assert_eq!(next_monitor(0, 1), 0);
    assert_eq!(next_monitor(5, 0), 0);
}

// ---- followed zoom --------------------------------------------------------------------------------------------------

const SECOND: SizeD = SizeD {
    width: 800.0,
    height: 600.0,
};

fn zoomed(x: f64, y: f64) -> MainView {
    MainView {
        is_fit: false,
        image: RectD {
            x,
            y,
            width: 2000.0,
            height: 1000.0,
        },
        client: SizeD {
            width: 1000.0,
            height: 500.0,
        },
        dpi: 1.0,
        source: (4000, 2000),
    }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> RectD {
    RectD { x, y, width, height }
}

#[test]
fn a_followed_zoom_keeps_the_device_pixels_and_the_centre() {
    let fit = rect(0.0, 100.0, 800.0, 400.0);
    let main = zoomed(-500.0, -250.0);
    assert_eq!(follow_view(&MainView { is_fit: true, ..main }, SECOND, 2.0), fit);
    assert_eq!(follow_view(&main, SECOND, 2.0), rect(-100.0, 50.0, 1000.0, 500.0));
    // At the left edge of the main window no gap opens on the second one.
    assert_eq!(
        follow_view(&zoomed(0.0, -250.0), SECOND, 2.0),
        rect(0.0, 50.0, 1000.0, 500.0)
    );
    for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert_eq!(follow_view(&main, SECOND, bad), fit, "{bad}");
        assert_eq!(follow_view(&MainView { dpi: bad, ..main }, SECOND, 2.0), fit, "{bad}");
    }
    assert_eq!(follow_view(&zoomed(f64::NAN, 0.0), SECOND, 2.0), fit);
    let no_source = MainView {
        is_fit: true,
        source: (0, 0),
        ..main
    };
    assert_eq!(follow_view(&no_source, SECOND, 2.0), RectD::default());
}

// ---- view model -----------------------------------------------------------------------------------------------------

/// The settings file in memory.
#[derive(Default)]
struct Store {
    stored: SecondScreenSettings,
    saves: Mutex<Vec<SecondScreenSettings>>,
}

impl SecondScreenStore for Store {
    fn load(&self) -> SecondScreenSettings {
        self.stored.clone()
    }

    fn save(&self, value: &SecondScreenSettings) -> io::Result<()> {
        lock(&self.saves).push(value.clone());
        Ok(())
    }
}

fn connect(env: &mut MainEnv, stored: SecondScreenSettings) -> Arc<Store> {
    let store = Arc::new(Store {
        stored,
        saves: Mutex::default(),
    });
    env.vm.set_second_screen_store(store.clone());
    env.vm.start_second_screen();
    env.settle();
    store
}

/// A started feature with its window open over a folder of `names`.
fn opened(mut env: MainEnv, names: &[&str]) -> (MainEnv, Arc<Store>, Vec<String>) {
    let store = connect(&mut env, SecondScreenSettings::default());
    let (folder, files) = env.images("second_screen", names);
    env.open(&folder);
    key(&mut env, FeatureKey::SecondToggle);
    (env, store, files)
}

fn key(env: &mut MainEnv, key: FeatureKey) {
    env.vm.apply_feature_command(ReviewCommand::feature(key));
    env.settle();
}

fn choose(env: &mut MainEnv, entry: &str) {
    env.vm.apply_feature(&format!("Feature.SecondScreen.{entry}"));
    env.settle();
}

fn entries(env: &MainEnv) -> Vec<MenuItemModel> {
    let menu = env.vm.feature_menu();
    let ours = menu
        .iter()
        .flat_map(|item| &item.children)
        .find(|item| item.id == "Feature.SecondScreen");
    ours.map(|item| item.children.clone()).unwrap_or_default()
}

fn locked_path(env: &MainEnv) -> Option<String> {
    match env.vm.second_screen_view().content {
        SecondScreenContent::Locked { path, .. } => Some(path),
        _ => None,
    }
}

fn caption(env: &MainEnv) -> String {
    env.vm.second_screen_view().caption_text
}

#[test]
fn nothing_shows_before_the_shell_starts_the_feature() {
    let mut env = MainEnv::new();
    let store = Arc::new(Store::default());
    env.vm.set_second_screen_store(store.clone());
    env.settle();

    assert!(env.vm.feature_menu().is_empty());
    assert!(env.vm.feature_keys().is_empty());
    choose(&mut env, "Toggle");
    assert!(!env.vm.second_screen_view().open);
    assert!(lock(&store.saves).is_empty());
}

#[test]
fn a_stored_open_window_is_open_after_the_start_and_nothing_is_written() {
    let mut env = MainEnv::new();
    let stored = SecondScreenSettings {
        open: true,
        ..SecondScreenSettings::default()
    };
    let store = connect(&mut env, stored);

    assert!(env.vm.second_screen_view().open);
    assert!(lock(&store.saves).is_empty());
}

#[test]
fn every_entry_but_the_first_waits_for_the_window() {
    for (vietnamese, title, first) in [
        (false, "Second screen", "Show the second screen"),
        (true, "Màn hình phụ", "Mở màn hình phụ"),
    ] {
        let mut env = MainEnv::with_options(EnvOptions {
            vietnamese,
            ..EnvOptions::default()
        });
        connect(&mut env, SecondScreenSettings::default());
        let ours = &env.vm.feature_menu()[1].children[0];
        assert_eq!(ours.text, title);

        let closed = entries(&env);
        assert_eq!(closed.len(), 10);
        assert_eq!(closed[0].text, first);
        assert_eq!(closed[0].shortcut_text.as_deref(), Some("F12"));
        assert!(closed[0].is_enabled && !closed[0].is_checked);
        assert!(closed.iter().skip(1).all(|entry| !entry.is_enabled));
        assert!(env.vm.feature_keys().contains(FeatureKey::SecondToggle));
        assert!(!env.vm.feature_keys().contains(FeatureKey::SecondMode));

        choose(&mut env, "Toggle");
        assert!(entries(&env).iter().all(|entry| entry.is_enabled));
        assert!(env.vm.feature_keys().contains(FeatureKey::SecondMode));
        assert!(env.vm.feature_keys().contains(FeatureKey::SecondLock));
    }
}

#[test]
fn the_window_follows_the_photo_of_the_main_window() {
    let (mut env, _, _) = opened(MainEnv::new(), &["a.png", "b.png"]);

    assert!(matches!(
        env.vm.second_screen_view().content,
        SecondScreenContent::Follow
    ));
    assert_eq!(caption(&env), "a.png  1 / 2");
    env.vm.next();
    env.settle();
    assert_eq!(caption(&env), "b.png  2 / 2");
    choose(&mut env, "Caption");
    assert_eq!(caption(&env), "");
}

/// Every decode of `b.png` fails.
struct BrokenPhoto(Arc<SizedDecoder>);

impl ImageDecoder for BrokenPhoto {
    fn decode(&self, request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        if request.path.file_name() == Some(Path::new("b.png").as_os_str()) {
            return Err(DecodeError::InvalidData {
                message: "broken".to_owned(),
            });
        }
        self.0.decode(request)
    }

    fn read_info(&self, path: &str) -> Result<ImageInfo, DecodeError> {
        self.0.read_info(path)
    }
}

#[test]
fn a_photo_that_cannot_be_decoded_leaves_the_window_empty() {
    let env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(BrokenPhoto(SizedDecoder::new())),
        ..EnvOptions::default()
    });
    let (mut env, _, _) = opened(env, &["a.png", "b.png"]);

    env.vm.next();
    env.settle();

    let view = env.vm.second_screen_view();
    assert!(
        matches!(&view.content, SecondScreenContent::Empty(text) if text == "No photo to show"),
        "{:?}",
        view.content
    );
    assert_eq!(view.caption_text, "");
}

#[test]
fn a_locked_photo_left_alone_in_compare_refuses_changes() {
    let env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(BrokenPhoto(SizedDecoder::new())),
        ..EnvOptions::default()
    });
    let (mut env, _, _) = opened(env, &["a.png", "b.png"]);
    let recycle = ReviewCommand::new(ReviewCommandType::Recycle);
    choose(&mut env, "Mode.Compare");
    assert_eq!(env.vm.second_screen_key_policy(recycle), SecondKeyPolicy::Pass);

    env.vm.next();
    env.settle();

    let view = env.vm.second_screen_view();
    assert!(
        matches!(view.content, SecondScreenContent::Pair { current: None, .. }),
        "{:?}",
        view.content
    );
    assert_eq!(env.vm.second_screen_key_policy(recycle), SecondKeyPolicy::Refuse);
    assert_eq!(
        env.vm
            .second_screen_key_policy(ReviewCommand::new(ReviewCommandType::Previous)),
        SecondKeyPolicy::Pass
    );
}

#[test]
fn the_grid_of_a_folder_with_photos_is_shown() {
    let (mut env, _, _) = opened(MainEnv::new(), &["a.png", "b.png"]);

    choose(&mut env, "Mode.Grid");

    let view = env.vm.second_screen_view();
    assert!(matches!(view.content, SecondScreenContent::Grid), "{:?}", view.content);
    assert_eq!(view.caption_text, "");
}

#[test]
fn an_empty_folder_has_nothing_to_show_or_to_lock() {
    let (mut env, _, _) = opened(MainEnv::new(), &[]);

    for entry in ["Mode.Loupe", "Mode.Grid"] {
        choose(&mut env, entry);
        assert!(
            matches!(env.vm.second_screen_view().content, SecondScreenContent::Empty(_)),
            "{entry}"
        );
    }
    choose(&mut env, "Mode.Locked");
    assert_eq!(env.vm.second_screen_view().mode, SecondScreenMode::Grid);
    // The key skips the two modes that need a photo.
    key(&mut env, FeatureKey::SecondMode);
    key(&mut env, FeatureKey::SecondMode);
    assert_eq!(env.vm.second_screen_view().mode, SecondScreenMode::Grid);
}

#[test]
fn a_survey_of_the_main_window_is_mirrored() {
    let (mut env, _, _) = opened(MainEnv::new(), &["a.png", "b.png"]);

    env.vm.toggle_survey();
    env.settle();

    let view = env.vm.second_screen_view();
    assert!(
        matches!(view.content, SecondScreenContent::MainCells),
        "{:?}",
        view.content
    );
    assert_eq!(view.caption_text, "");
    choose(&mut env, "Mode.Locked");
    assert_eq!(env.vm.second_screen_view().mode, SecondScreenMode::Loupe);
}

#[test]
fn the_locked_photo_stays_while_the_main_window_moves_on() {
    let (mut env, _, files) = opened(MainEnv::new(), &["a.png", "b.png", "c.png"]);

    key(&mut env, FeatureKey::SecondLock);
    env.vm.next();
    env.settle();

    assert_eq!(locked_path(&env).as_ref(), Some(&files[0]));
    assert_eq!(caption(&env), "a.png  1 / 3  Locked");

    key(&mut env, FeatureKey::SecondMode);
    match env.vm.second_screen_view().content {
        SecondScreenContent::Pair {
            locked_path,
            current: Some((_, current)),
            ..
        } => assert_eq!((&locked_path, &current), (&files[0], &files[1])),
        other => panic!("{other:?}"),
    }

    key(&mut env, FeatureKey::SecondLock);
    assert_eq!(env.vm.second_screen_view().mode, SecondScreenMode::Loupe);
    assert!(matches!(
        env.vm.second_screen_view().content,
        SecondScreenContent::Follow
    ));
}

#[test]
fn compare_without_a_lock_locks_the_current_photo() {
    let (mut env, _, files) = opened(MainEnv::new(), &["a.png", "b.png"]);

    choose(&mut env, "Mode.Compare");

    match env.vm.second_screen_view().content {
        SecondScreenContent::Pair { locked_path, .. } => assert_eq!(locked_path, files[0]),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_lock_ends_when_the_photo_or_the_folder_goes() {
    let (mut env, _, _) = opened(MainEnv::new(), &["a.png", "b.png"]);
    choose(&mut env, "Mode.Locked");
    env.vm.recycle();
    env.settle();
    assert_eq!(env.vm.second_screen_view().mode, SecondScreenMode::Loupe);
    assert!(matches!(
        env.vm.second_screen_view().content,
        SecondScreenContent::Follow
    ));

    choose(&mut env, "Mode.Locked");
    let (other, _) = env.images("second_screen_other", &["x.png"]);
    env.open(&other);
    assert_eq!(env.vm.second_screen_view().mode, SecondScreenMode::Loupe);
    assert_eq!(caption(&env), "x.png  1 / 1");
}

/// Every command kind, and whether it would change a photo.
fn every_kind() -> [(ReviewCommandType, bool); 73] {
    use ReviewCommandType as C;
    [
        (C::Fullscreen, false),
        (C::ExitFullscreen, false),
        (C::Close, false),
        (C::NextFolder, false),
        (C::PreviousFolder, false),
        (C::FirstImage, false),
        (C::LastImage, false),
        (C::Undo, true),
        (C::ToggleCompare, false),
        (C::RunAction, true),
        (C::Recycle, true),
        (C::Skip, false),
        (C::ToggleFit, false),
        (C::ZoomIn, false),
        (C::ZoomOut, false),
        (C::ZoomActualSize, false),
        (C::ToggleInfoOverlay, false),
        (C::Next, false),
        (C::Previous, false),
        (C::MoveToFolder, true),
        (C::CopyToFolder, true),
        (C::ClickZoom, false),
        (C::FitWidth, false),
        (C::FitHeight, false),
        (C::ToggleKeepZoom, false),
        (C::OpenFolder, false),
        (C::CustomZoom, false),
        (C::ToggleCaptureMember, false),
        (C::FitWidth2, false),
        (C::Refresh, false),
        (C::OpenInDefaultEditor, true),
        (C::RenameFile, true),
        (C::SetRating, true),
        (C::SetFlag, true),
        (C::SetLabel, true),
        (C::ToggleQuickCollection, true),
        (C::MarkForSurvey, true),
        (C::ToggleSurvey, false),
        (C::SurveyPrevious, false),
        (C::SurveyNext, false),
        (C::SurveyDrop, false),
        (C::ExportJpeg, true),
        (C::ToggleEdit, true),
        (C::EditSelect, true),
        (C::EditAdjust, true),
        (C::EditReset, true),
        (C::ShowGrid, false),
        (C::ShowLoupe, false),
        (C::ShowDevelop, true),
        (C::TwoPhotoView, false),
        (C::TogglePanels, false),
        (C::GridMove, false),
        (C::CellSize, false),
        (C::WorkspaceEscape, false),
        (C::ZoomToggleActual, false),
        (C::ToggleFilterBar, false),
        (C::ToggleBeforeAfter, false),
        (C::ToggleCrop, true),
        (C::CopyEdits, true),
        (C::PasteEdits, true),
        (C::EditUndo, true),
        (C::SelectAll, false),
        (C::EditRedo, true),
        (C::EditTurn, true),
        (C::AddKeywords, true),
        (C::MaskKey, true),
        (C::ApplyMetadataTemplate, true),
        (C::GuideKey, true),
        (C::CurveDelete, true),
        (C::AutoTone, true),
        (C::ToggleSpot, true),
        (C::Feature, false),
        (C::AppKey, false),
    ]
}

#[test]
fn the_list_of_keys_names_the_feature_keys_that_work_now() {
    let (env, _, _) = opened(MainEnv::new(), &["a.png"]);
    let text = env.vm.shortcut_help_text();
    assert!(text.contains("F12: Second screen"), "{text}");
}

#[test]
fn a_locked_window_refuses_what_would_hit_another_photo() {
    let (mut env, _, _) = opened(MainEnv::new(), &["a.png"]);
    for locked in [false, true] {
        if locked {
            choose(&mut env, "Mode.Locked");
        }
        for (code, (kind, changes)) in (0_u8..).zip(every_kind()) {
            assert_eq!(kind as u8, code, "the table misses a kind before {kind:?}");
            let expected = match kind {
                ReviewCommandType::Fullscreen | ReviewCommandType::Close => SecondKeyPolicy::ToggleSecondFullScreen,
                ReviewCommandType::ExitFullscreen | ReviewCommandType::WorkspaceEscape => {
                    SecondKeyPolicy::ToggleSecondFullScreen
                }
                _ if locked && changes => SecondKeyPolicy::Refuse,
                _ => SecondKeyPolicy::Pass,
            };
            let policy = env.vm.second_screen_key_policy(ReviewCommand::new(kind));
            assert_eq!(policy, expected, "{kind:?} locked={locked}");
        }
    }
    for (key, changes) in [
        (FeatureKey::StackGroup, true),
        (FeatureKey::StackUngroup, true),
        (FeatureKey::StackToggle, false),
        (FeatureKey::StackTop, true),
        (FeatureKey::VideoPlay, false),
    ] {
        let expected = if changes {
            SecondKeyPolicy::Refuse
        } else {
            SecondKeyPolicy::Pass
        };
        let policy = env.vm.second_screen_key_policy(ReviewCommand::feature(key));
        assert_eq!(policy, expected, "{key:?}");
    }
    env.vm.second_screen_refused();
    assert_eq!(
        env.vm.status_text(),
        "The second screen shows a locked photo; use the main window"
    );
}

#[test]
fn escape_and_close_never_reach_the_main_window() {
    let (mut env, _, _) = opened(MainEnv::new(), &["a.png"]);
    env.vm.second_screen_toggle_full_screen();
    env.settle();

    for command in [
        ReviewCommand::CLOSE,
        ReviewCommand::EXIT_FULLSCREEN,
        ReviewCommand::WORKSPACE_ESCAPE,
    ] {
        assert_eq!(env.vm.second_screen_key_policy(command), SecondKeyPolicy::Ignore);
    }
    assert_eq!(
        env.vm.second_screen_key_policy(ReviewCommand::FULLSCREEN),
        SecondKeyPolicy::ToggleSecondFullScreen
    );
    assert_eq!(
        env.vm
            .second_screen_key_policy(ReviewCommand::feature(FeatureKey::SecondToggle)),
        SecondKeyPolicy::CloseSecond
    );
    assert_eq!(
        env.vm
            .second_screen_key_policy(ReviewCommand::feature(FeatureKey::SecondLock)),
        SecondKeyPolicy::Pass
    );
}

#[test]
fn the_settings_are_written_only_when_they_change() {
    let (mut env, store, _) = opened(MainEnv::new(), &["a.png"]);
    assert_eq!(lock(&store.saves).len(), 1);
    assert!(lock(&store.saves)[0].open);

    choose(&mut env, "Mode.Loupe");
    env.vm.next();
    env.settle();
    assert_eq!(lock(&store.saves).len(), 1);

    let monitor = SavedMonitor {
        interface_path: "path".to_owned(),
        device_name: "DISPLAY2".to_owned(),
    };
    for _ in 0..2 {
        env.vm
            .second_screen_placed(monitor.clone(), ScreenRect::new(10, 20, 810, 620), false);
        env.settle();
    }
    assert_eq!(lock(&store.saves).len(), 2);

    // The full screen rectangle does not replace the window to go back to.
    env.vm.second_screen_placed(monitor.clone(), LAPTOP, true);
    env.settle();
    let last = lock(&store.saves).last().cloned().unwrap_or_default();
    assert_eq!(last.window, Some([10, 20, 810, 620]));
    assert_eq!(last.monitor, Some(monitor));
    assert!(last.full_screen);

    env.vm.second_screen_failed("No window");
    env.settle();
    assert!(!env.vm.second_screen_view().open);
    assert_eq!(env.vm.status_text(), "No window");
    assert_eq!(lock(&store.saves).last().map(|saved| saved.open), Some(false));
}

/// One monitor, or the saved one unplugged: the plan gives a window although the preference is full screen.
#[test]
fn a_window_the_plan_did_not_put_on_the_full_screen_is_treated_as_a_window() {
    let (mut env, store, _) = opened(MainEnv::new(), &["a.png"]);
    let ticked = |env: &MainEnv| {
        entries(env)
            .iter()
            .any(|entry| entry.id == "Feature.SecondScreen.FullScreen" && entry.is_checked)
    };
    assert!(env.vm.second_screen_view().full_screen && ticked(&env));

    env.vm.second_screen_shown(false);
    env.settle();

    assert!(!env.vm.second_screen_view().full_screen && !ticked(&env));
    assert_eq!(
        env.vm.second_screen_key_policy(ReviewCommand::EXIT_FULLSCREEN),
        SecondKeyPolicy::Ignore
    );
    assert!(env.vm.second_screen_settings().full_screen);
    assert_eq!(lock(&store.saves).len(), 1);

    // One press is enough, and the preference had this value already.
    env.vm.second_screen_toggle_full_screen();
    env.settle();
    assert!(env.vm.second_screen_view().full_screen && ticked(&env));
    assert_eq!(lock(&store.saves).len(), 1);

    env.vm.second_screen_shown(false);
    key(&mut env, FeatureKey::SecondToggle);
    key(&mut env, FeatureKey::SecondToggle);
    assert!(env.vm.second_screen_view().full_screen);
}

#[test]
fn the_menu_of_the_second_window_holds_the_entries_of_the_submenu() {
    let mut env = MainEnv::new();
    assert!(env.vm.second_screen_window_menu().is_empty());
    connect(&mut env, SecondScreenSettings::default());

    let ids = |items: &[MenuItemModel]| items.iter().map(|item| item.id.clone()).collect::<Vec<_>>();
    let ours = ids(&env.vm.second_screen_window_menu());

    assert!(ours.contains(&"Feature.SecondScreen.Toggle".to_owned()), "{ours:?}");
    assert_eq!(ours, ids(&entries(&env)));
}

#[test]
fn a_zoom_beyond_the_preview_loads_the_original_and_keeps_the_view() {
    let decoder = SizedDecoder::new();
    let gate = decoder.gate("a.png");
    let env = MainEnv::with_options(EnvOptions {
        decoder,
        ..EnvOptions::default()
    });
    let (mut env, _, _) = opened(env, &["a.png"]);
    env.viewer.borrow_mut().set_dpi_scale(1.0);
    // Fit is 600 px wide here: the preview is enough for the main window.
    env.viewer.borrow_mut().update_viewport(600.0, 400.0, true);
    let zoom = env.viewer.borrow().zoom();
    assert!(!env.vm.presenter().zoom_detail().is_showing_original());

    env.vm.second_screen_wants_zoom(2.0);

    assert!(env.vm.presenter().zoom_detail().pending_load());
    gate.open();
    env.settle();
    assert!(env.vm.presenter().zoom_detail().is_showing_original());
    assert!(env.viewer.borrow().is_fit());
    assert_eq!(env.viewer.borrow().zoom(), zoom);
}

#[test]
fn a_zoom_without_photos_does_nothing() {
    let (mut env, _, _) = opened(MainEnv::new(), &[]);

    assert!(env.vm.second_screen_wants_zoom(2.0).is_empty());
    assert!(!env.vm.presenter().zoom_detail().pending_load());
}

#[test]
fn the_next_monitor_is_asked_for_once() {
    let (mut env, _, _) = opened(MainEnv::new(), &["a.png"]);
    assert!(!env.vm.second_screen_take_next_monitor());
    choose(&mut env, "NextMonitor");
    assert!(env.vm.second_screen_take_next_monitor());
    assert!(!env.vm.second_screen_take_next_monitor());
}
