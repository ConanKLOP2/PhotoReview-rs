//! Rust-only: Basic mode. Every command and key of the later features is off; the C# ones stay.

use crate::support;

use std::sync::{Arc, Mutex};

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::input::feature_keys::{FeatureKey, FeatureKeySet};
use pr_app::input::key_id::{KEY_ID_NAMES, KeyId};
use pr_app::input::primitives::KeyModifiers;
use pr_app::input::review_command::{ReviewCommand, ReviewCommandType as C};
use pr_app::input::shortcut_router::{RouteState, ShortcutRouter, SurveyKeys, WorkspaceKeys};
use pr_app::viewmodels::main::{SecondScreenStore, WorkspaceStore};
use pr_core::edit::recipe::EditRecipe;
use pr_core::library::json_store::StoreError;
use pr_core::settings::app_settings::AppSettings;
use pr_core::settings::second_screen::SecondScreenSettings;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::LookError;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

use crate::video_refusals::show_videos;

/// Every command kind, in the order of its value.
const ALL: [C; 73] = [
    C::Fullscreen,
    C::ExitFullscreen,
    C::Close,
    C::NextFolder,
    C::PreviousFolder,
    C::FirstImage,
    C::LastImage,
    C::Undo,
    C::ToggleCompare,
    C::RunAction,
    C::Recycle,
    C::Skip,
    C::ToggleFit,
    C::ZoomIn,
    C::ZoomOut,
    C::ZoomActualSize,
    C::ToggleInfoOverlay,
    C::Next,
    C::Previous,
    C::MoveToFolder,
    C::CopyToFolder,
    C::ClickZoom,
    C::FitWidth,
    C::FitHeight,
    C::ToggleKeepZoom,
    C::OpenFolder,
    C::CustomZoom,
    C::ToggleCaptureMember,
    C::FitWidth2,
    C::Refresh,
    C::OpenInDefaultEditor,
    C::RenameFile,
    // Rust-only from here.
    C::SetRating,
    C::SetFlag,
    C::SetLabel,
    C::ToggleQuickCollection,
    C::MarkForSurvey,
    C::ToggleSurvey,
    C::SurveyPrevious,
    C::SurveyNext,
    C::SurveyDrop,
    C::ExportJpeg,
    C::ToggleEdit,
    C::EditSelect,
    C::EditAdjust,
    C::EditReset,
    C::ShowGrid,
    C::ShowLoupe,
    C::ShowDevelop,
    C::TwoPhotoView,
    C::TogglePanels,
    C::GridMove,
    C::CellSize,
    C::WorkspaceEscape,
    C::ZoomToggleActual,
    C::ToggleFilterBar,
    C::ToggleBeforeAfter,
    C::ToggleCrop,
    C::CopyEdits,
    C::PasteEdits,
    C::EditUndo,
    C::SelectAll,
    C::EditRedo,
    C::EditTurn,
    C::AddKeywords,
    C::MaskKey,
    C::ApplyMetadataTemplate,
    C::GuideKey,
    C::CurveDelete,
    C::AutoTone,
    C::ToggleSpot,
    C::Feature,
    C::AppKey,
];

#[test]
fn only_the_csharp_commands_exist_in_basic_mode() {
    for (value, kind) in ALL.into_iter().enumerate() {
        assert_eq!(kind as usize, value, "{kind:?}");
        assert_eq!(
            kind.available_in_basic_mode(),
            value <= C::RenameFile as usize,
            "{kind:?}"
        );
    }
}

#[test]
fn no_key_reaches_a_later_command_and_every_key_answers_as_without_the_features() {
    let settings = AppSettings::default();
    let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
    let features: FeatureKeySet = FeatureKey::ALL.into_iter().collect();
    for (name, _) in KEY_ID_NAMES {
        let key = KeyId::from_name(name).unwrap();
        for bits in 0..16_u8 {
            let modifiers = KeyModifiers(bits);
            for flags in 0..32_u8 {
                let plain = RouteState {
                    is_fullscreen: flags & 1 != 0,
                    is_compare_visible: flags & 2 != 0,
                    ..RouteState::new(false, flags & 4 == 0)
                };
                let everything_on = RouteState {
                    rating_enabled: true,
                    collections_enabled: true,
                    survey: if flags & 8 == 0 {
                        SurveyKeys::Closed
                    } else {
                        SurveyKeys::Open
                    },
                    is_edit_mode: flags & 16 != 0,
                    workspace: if flags & 16 == 0 {
                        WorkspaceKeys::Grid
                    } else {
                        WorkspaceKeys::Develop
                    },
                    curve_point: true,
                    features,
                    basic: true,
                    ..plain
                };
                let got = router.try_resolve(key, KeyId::NONE, modifiers, everything_on);
                assert!(
                    got.is_none_or(|command| command.kind.available_in_basic_mode()),
                    "{name} {bits} {flags}: {got:?}"
                );
                let baseline = RouteState { basic: true, ..plain };
                assert_eq!(
                    got,
                    router.try_resolve(key, KeyId::NONE, modifiers, baseline),
                    "{name} {bits} {flags}"
                );
                // The C# router, except for Ctrl+E and E, which it does not have.
                if key != KeyId::E {
                    assert_eq!(
                        got,
                        router.try_resolve(key, KeyId::NONE, modifiers, plain),
                        "{name} {bits} {flags}"
                    );
                }
            }
        }
    }
    let basic = RouteState {
        basic: true,
        ..RouteState::new(false, true)
    };
    for modifiers in [KeyModifiers::NONE, KeyModifiers::CONTROL] {
        assert_ne!(
            router.try_resolve(KeyId::E, KeyId::NONE, modifiers, basic),
            Some(ReviewCommand::TOGGLE_EDIT)
        );
        assert_ne!(
            router.try_resolve(KeyId::E, KeyId::NONE, modifiers, basic),
            Some(ReviewCommand::EXPORT_JPEG)
        );
    }
}

#[derive(Default)]
struct Store(Mutex<Vec<WorkspaceSettings>>);

impl WorkspaceStore for Store {
    fn save(&self, value: &WorkspaceSettings) -> std::io::Result<()> {
        lock(&self.0).push(*value);
        Ok(())
    }
}

pub(crate) struct Edits;

impl EditSource for Edits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: EditRecipe::default(),
            fingerprint: pr_core::edit::store::Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

fn open(basic_mode: bool) -> (MainEnv, Arc<Store>) {
    let mut env = MainEnv::new();
    let store = Arc::new(Store::default());
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
    });
    env.vm.set_develop(Arc::new(Edits), renderer);
    env.vm.set_workspace_store(
        Arc::clone(&store) as Arc<dyn WorkspaceStore>,
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            basic_mode,
            ..WorkspaceSettings::default()
        },
    );
    let (folder, _) = env.images("album", &["a.jpg", "b.jpg", "c.jpg"]);
    env.open(&folder);
    env.settle();
    (env, store)
}

#[test]
fn the_switch_round_trips_and_keeps_the_stored_layout() {
    let (mut env, store) = open(false);
    assert_eq!(env.vm.basic_switch_state().map(|(on, _)| on), Some(false));
    assert_ne!(env.vm.workspace_keys(), WorkspaceKeys::Off);

    env.vm.toggle_edit_mode();
    env.settle();
    assert!(env.vm.is_edit_mode());

    env.vm.toggle_basic_mode();
    env.settle();
    assert!(env.vm.basic_mode());
    assert!(!env.vm.is_edit_mode());
    assert_eq!(env.vm.workspace_keys(), WorkspaceKeys::Off);
    assert_eq!(env.vm.workspace_chrome().settings.layout, LayoutChoice::Classic);
    assert!(!env.vm.workspace_frame_info().switch_available);
    let saved = *lock(&store.0).last().unwrap();
    assert!(saved.basic_mode);
    assert_eq!(saved.layout, LayoutChoice::Workspace);

    env.vm.toggle_basic_mode();
    env.settle();
    assert!(!env.vm.basic_mode());
    assert_ne!(env.vm.workspace_keys(), WorkspaceKeys::Off);
    assert!(env.vm.workspace_frame_info().switch_available);
    assert!(!lock(&store.0).last().unwrap().basic_mode);
}

#[test]
fn the_view_model_refuses_every_later_entry_point() {
    let (mut env, _store) = open(true);
    let vm = &mut env.vm;

    assert!(!vm.rating_enabled());
    assert!(!vm.collections_enabled());
    assert!(vm.feature_menu().is_empty());
    assert_eq!(vm.feature_keys(), FeatureKeySet::default());
    assert!(vm.library_menu_state().is_none());
    assert!(vm.collection_menu_state().is_none());
    assert!(vm.edit_menu_state().is_none());
    assert!(vm.export_menu_state().is_none());
    assert!(vm.workspace_menu_language().is_none());
    assert!(vm.toggle_edit_mode().is_empty());
    assert!(vm.export_current().is_empty());
    assert!(vm.switch_layout().is_empty());
    assert!(vm.mark_for_survey().is_empty());
    assert!(vm.toggle_survey().is_empty());
    assert!(vm.toggle_quick_collection().is_empty());
    for key in FeatureKey::ALL {
        assert!(
            vm.apply_feature_command(ReviewCommand::feature(key)).is_empty(),
            "{key:?}"
        );
    }
    let state = vm.route_state();
    assert!(state.basic && !state.is_edit_mode && state.workspace == WorkspaceKeys::Off);
}

#[test]
fn it_does_not_turn_on_during_a_file_action_but_turns_off_at_any_time() {
    let (mut env, _store) = open(false);
    assert!(env.gate.try_enter());
    env.vm.toggle_basic_mode();
    assert!(!env.vm.basic_mode());
    env.gate.exit();
    env.settle();
    env.vm.toggle_basic_mode();
    env.settle();
    assert!(env.vm.basic_mode());
    assert!(env.gate.try_enter());
    env.vm.toggle_basic_mode();
    assert!(!env.vm.basic_mode());
    env.gate.exit();
    env.settle();
}

struct OpenWindow;

impl SecondScreenStore for OpenWindow {
    fn load(&self) -> SecondScreenSettings {
        SecondScreenSettings {
            open: true,
            ..SecondScreenSettings::default()
        }
    }

    fn save(&self, _value: &SecondScreenSettings) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn videos_and_the_second_screen_leave_and_return_with_the_switch() {
    let (mut env, _store) = open(false);
    env.vm.set_second_screen_store(Arc::new(OpenWindow));
    env.vm.start_second_screen();
    env.settle();
    show_videos(&mut env);
    let (folder, _) = env.images("mixed", &["a.jpg", "b.mp4"]);
    env.open(&folder);
    env.settle();
    assert_eq!(env.names(), ["a.jpg", "b.mp4"]);
    assert!(env.vm.videos_shown());
    assert!(env.vm.second_screen_wanted());

    env.vm.toggle_basic_mode();
    env.settle();
    assert_eq!(env.names(), ["a.jpg"]);
    assert!(!env.vm.videos_shown());
    assert!(!env.vm.second_screen_wanted());

    env.vm.toggle_basic_mode();
    env.settle();
    assert_eq!(env.names(), ["a.jpg", "b.mp4"]);
    assert!(env.vm.second_screen_wanted());
}
