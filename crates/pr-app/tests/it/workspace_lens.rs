//! The "Lens corrections" panel of Develop and the paste of the lens correction on one photo. Rust-only, no C#
//! counterpart. Fake edit source and renderer; the save delay is a job the test runs.

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::coordinators::lens_lookup::LensRefusal;
use pr_app::input::primitives::RectD;
use pr_app::localization::feature_texts::{self, FeatureText};
use pr_app::menus::edit::EditAction;
use pr_app::viewmodels::edit::EditParam;
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::builder::{CHAR_WIDTH, HEADER_INDEX, PanelBuilder};
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot, lens as lens_panel};
use pr_app::workspace::scene::{ItemKind, SceneItem};
use pr_core::edit::recipe::{EditRecipe, Geometry, LensRecipe};
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::render::LookError;
use pr_imaging::develop::{ProfileRefusal, RenderScale};
use support::main_env::MainEnv;
use support::preview_fakes::lock;

/// Every photo opens with the recipe last saved for any of them, so one test sets the start of its photo.
#[derive(Default)]
struct FakeStore {
    recipe: Mutex<EditRecipe>,
}

impl EditSource for FakeStore {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: lock(&self.recipe).clone(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, _photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        *lock(&self.recipe) = handle.recipe.clone();
        Ok(())
    }
}

struct NoWorkspaceFile;

impl WorkspaceStore for NoWorkspaceFile {
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}

fn settle(env: &mut MainEnv) {
    env.settle();
    env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
}

/// Edit mode on the first of two photos in `layout`, `recipe` stored for it.
fn editing(layout: LayoutChoice, recipe: EditRecipe) -> MainEnv {
    let mut env = MainEnv::new();
    let store = Arc::new(FakeStore::default());
    *lock(&store.recipe) = recipe;
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.clone()))))
    });
    env.vm.set_develop(store as Arc<dyn EditSource>, renderer);
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    env.vm.set_workspace_store(
        Arc::new(NoWorkspaceFile),
        WorkspaceSettings {
            layout,
            ..WorkspaceSettings::default()
        },
    );
    let (folder, _) = env.images("album", &["a.jpg", "b.jpg"]);
    env.open(&folder);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert!(env.vm.edit_recipe().is_some());
    env
}

fn target(env: &MainEnv) -> (String, i64) {
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    (photo, env.vm.workspace_revisions().folder)
}

fn choose(env: &mut MainEnv, action: &EditAction) {
    let state = env.vm.edit_menu_state().expect("a quick edit menu");
    env.vm.apply_edit_action(&state.photo, state.folder_epoch, action);
    settle(env);
}

fn lens() -> LensRecipe {
    LensRecipe {
        distortion: 20,
        ca_red: -5,
        falloff: 30,
        falloff_mid: -10,
        defringe: 40,
        ..LensRecipe::default()
    }
}

fn items(env: &MainEnv, language: &str) -> Vec<SceneItem> {
    let snapshot = panels::read(PanelKind::Lens, &env.vm, &ShellSnapshot::default());
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 250.0,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(PanelKind::Lens.owner(), area, language);
    panels::build(&snapshot, &mut builder);
    builder.finish(false).items
}

fn texts(env: &MainEnv, language: &str) -> Vec<String> {
    items(env, language)
        .into_iter()
        .filter_map(|item| match item.kind {
            ItemKind::Header { text, .. } | ItemKind::Label { text } => Some(text),
            _ => None,
        })
        .collect()
}

/// Which sliders can be moved, top to bottom.
fn enabled(env: &MainEnv) -> Vec<bool> {
    items(env, "en")
        .into_iter()
        .filter(|item| matches!(item.kind, ItemKind::Slider { .. }))
        .map(|item| item.enabled)
        .collect()
}

fn history(env: &MainEnv) -> Vec<String> {
    let PanelSnapshot::History(snapshot) = panels::read(PanelKind::History, &env.vm, &ShellSnapshot::default()) else {
        panic!("history snapshot");
    };
    snapshot.rows.into_iter().map(|row| row.text).collect()
}

#[test]
fn the_panel_shows_every_lens_value_and_the_midpoint_from_zero_to_hundred() {
    let env = editing(
        LayoutChoice::Workspace,
        EditRecipe {
            lens: lens(),
            ..EditRecipe::default()
        },
    );

    assert_eq!(
        texts(&env, "en"),
        [
            "Lens corrections",
            "Distortion +20",
            "Red/cyan edges -5",
            "Blue/yellow edges 0",
            "Corner brightness +30",
            "Midpoint 40",
            "Purple fringe 40",
        ]
    );
    assert_eq!(texts(&env, "vi")[0], "Hiệu chỉnh ống kính");
    assert_eq!(enabled(&env), [true; 6]);
}

#[test]
fn the_midpoint_needs_corner_light() {
    let env = editing(LayoutChoice::Workspace, EditRecipe::default());

    assert_eq!(texts(&env, "en")[5], "Midpoint 50");
    assert_eq!(enabled(&env), [true, true, true, true, false, true]);
}

#[test]
fn history_names_each_lens_value_and_clearing_the_light_as_one() {
    let mut env = editing(LayoutChoice::Workspace, EditRecipe::default());
    let (photo, epoch) = target(&env);
    env.vm.edit_set(&photo, epoch, EditParam::Distortion, 20);
    env.vm.edit_set(&photo, epoch, EditParam::CornerLight, 30);
    env.vm.edit_set(&photo, epoch, EditParam::CornerMidpoint, -10);
    env.vm.edit_clear(&photo, epoch, EditParam::CornerLight);

    assert_eq!(
        history(&env),
        [
            "Corner brightness 0",
            "Midpoint 40",
            "Corner brightness +30",
            "Distortion +20",
            "Start",
        ]
    );
}

#[test]
fn before_drops_the_lens_correction_and_keeps_the_turn() {
    let mut env = editing(
        LayoutChoice::Workspace,
        EditRecipe {
            geometry: Geometry {
                turns: 1,
                straighten: 0,
                ..Geometry::default()
            },
            lens: lens(),
            ..EditRecipe::default()
        },
    );

    env.vm.toggle_before_after();
    settle(&mut env);

    assert!(env.vm.is_before_shown());
    let Some(PlatformImage::Opaque(shown)) = env.vm.current_image() else {
        panic!("a render of the turned photo");
    };
    assert_eq!(
        shown.downcast_ref::<EditLook>(),
        Some(&EditLook {
            geometry: Geometry {
                turns: 1,
                straighten: 0,
                ..Geometry::default()
            },
            ..EditLook::default()
        })
    );
}

#[test]
fn paste_lens_correction_gives_one_photo_the_lens_values_only_as_one_step() {
    let mut env = editing(
        LayoutChoice::Workspace,
        EditRecipe {
            exposure: 40,
            lens: lens(),
            ..EditRecipe::default()
        },
    );
    choose(&mut env, &EditAction::Copy);
    assert!(
        env.vm
            .edit_menu_state()
            .is_some_and(|state| state.lens_paste && state.can_paste)
    );
    let (photo, epoch) = target(&env);
    env.vm.edit_reset_all(&photo, epoch);
    env.vm.edit_set(&photo, epoch, EditParam::Contrast, 15);
    let steps = history(&env).len();

    choose(&mut env, &EditAction::PasteLens);

    assert_eq!(
        env.vm.edit_recipe(),
        Some(EditRecipe {
            contrast: 15,
            lens: lens(),
            ..EditRecipe::default()
        })
    );
    assert_eq!(history(&env).len(), steps + 1);
}

#[test]
fn the_classic_layout_lists_no_lens_value() {
    let mut env = editing(LayoutChoice::Classic, EditRecipe::default());
    for _ in 0..EditParam::ALL.len() {
        let param = env.vm.edit_param().expect("edit mode");
        assert!(param.in_classic(), "{param:?}");
        let panel = env.vm.overlay_model().edit_panel.expect("panel");
        for row in panel.rows {
            assert!(!row.contains("Distortion") && !row.contains("Purple fringe"), "{row}");
        }
        env.vm.edit_select(1);
    }
    assert_eq!(env.vm.edit_param(), Some(EditParam::Straighten));
    assert!(env.vm.edit_menu_state().is_some_and(|state| !state.lens_paste));
}

#[test]
fn a_key_after_the_change_to_classic_does_not_move_a_lens_value() {
    let mut env = editing(LayoutChoice::Workspace, EditRecipe::default());
    let (photo, epoch) = target(&env);
    env.vm.edit_choose(&photo, epoch, EditParam::Distortion);

    env.vm.switch_layout();
    settle(&mut env);
    env.vm.edit_adjust(1, false);

    assert_eq!(env.vm.edit_param(), Some(EditParam::Exposure));
    assert_eq!(
        env.vm.edit_recipe(),
        Some(EditRecipe {
            exposure: 10,
            ..EditRecipe::default()
        })
    );
}

#[test]
fn the_change_to_classic_marks_a_listed_value_before_backspace_clears_it() {
    let mut env = editing(LayoutChoice::Workspace, EditRecipe::default());
    let (photo, epoch) = target(&env);
    env.vm.edit_set(&photo, epoch, EditParam::Exposure, 50);
    env.vm.edit_set(&photo, epoch, EditParam::Distortion, 20);

    assert!(env.vm.status_text().contains("Distortion"), "{}", env.vm.status_text());

    env.vm.switch_layout();
    settle(&mut env);

    assert_eq!(env.vm.edit_param(), Some(EditParam::Exposure));
    let panel = env.vm.overlay_model().edit_panel.expect("panel");
    assert!(
        panel.rows.iter().any(|row| row.starts_with("\u{25b8} Exposure")),
        "{:?}",
        panel.rows
    );
    assert!(!env.vm.status_text().contains("Distortion"), "{}", env.vm.status_text());

    env.vm.edit_reset(false);

    assert_eq!(
        env.vm.edit_recipe(),
        Some(EditRecipe {
            lens: LensRecipe {
                distortion: 20,
                ..LensRecipe::default()
            },
            ..EditRecipe::default()
        })
    );
}

/// The panel with both switches and the given texts under them, built in `language`.
fn with_texts(env: &MainEnv, language: &str, reason: ProfileRefusal, line: &str) -> Vec<SceneItem> {
    let text = |text: FeatureText<'_>| feature_texts::text_for(language, text);
    let PanelSnapshot::Lens(mut snapshot) = panels::read(PanelKind::Lens, &env.vm, &ShellSnapshot::default()) else {
        panic!("the lens panel");
    };
    let refused = text(FeatureText::LensProfileRefused(reason));
    snapshot.profile = Some(lens_panel::ProfileSwitch {
        text: text(FeatureText::LensProfileSwitch),
        on: false,
        tip: refused.clone(),
        refused: Some(refused),
    });
    snapshot.database = Some(lens_panel::DatabaseSwitch {
        text: text(FeatureText::LensDatabaseSwitch),
        on: true,
        enabled: true,
        line: line.to_owned(),
        note: Some(text(FeatureText::LensDatabaseCameraCorrected)),
    });
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 250.0,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(PanelKind::Lens.owner(), area, language);
    panels::build(&PanelSnapshot::Lens(snapshot), &mut builder);
    builder.finish(false).items
}

#[test]
fn every_text_of_the_panel_fits_the_column_in_both_languages() {
    let env = editing(LayoutChoice::Workspace, EditRecipe::default());
    let profiles = [
        ProfileRefusal::Unreadable,
        ProfileRefusal::Damaged,
        ProfileRefusal::TooLarge,
        ProfileRefusal::Unsupported,
        ProfileRefusal::Tangential,
        ProfileRefusal::OffCentre,
        ProfileRefusal::Size,
        ProfileRefusal::Values,
    ];
    let lenses = [
        LensRefusal::Unreadable,
        LensRefusal::NotInstalled,
        LensRefusal::NoCamera,
        LensRefusal::NoLensName,
        LensRefusal::UnknownLens,
        LensRefusal::Ambiguous,
        LensRefusal::OutsideFocal,
        LensRefusal::NotRectilinear,
        LensRefusal::SmallerSensor,
    ];
    for language in ["en", "vi"] {
        let text = |text: FeatureText<'_>| feature_texts::text_for(language, text);
        let mut lines: Vec<String> = lenses
            .into_iter()
            .map(|reason| text(FeatureText::LensDatabaseRefused(reason)))
            .collect();
        lines.push(text(FeatureText::LensDatabaseLooking));
        lines.push(text(FeatureText::LensDatabaseFileProfile));
        lines.push(text(FeatureText::LensDatabaseName {
            name: "Sigma 18-50mm F2.8 DC DN Contemporary 021 for Fujifilm X mount",
        }));
        for (at, line) in lines.iter().enumerate() {
            let reason = profiles[at % profiles.len()];
            let items = with_texts(&env, language, reason, line);
            let mut said = Vec::new();
            for item in items.iter().filter(|item| item.id.index != HEADER_INDEX) {
                let (text, width) = match &item.kind {
                    ItemKind::Label { text } => (text, item.rect.width),
                    // The box and its gap, as the painter leaves them.
                    ItemKind::Check { text, .. } => (text, item.rect.width - 18.0),
                    _ => continue,
                };
                let needed = f64::from(u32::try_from(text.chars().count()).expect("short")) * CHAR_WIDTH;
                assert!(needed <= width, "{language}: {text}");
                said.push(text.as_str());
            }
            // Nothing is lost in the wrapping.
            let said = said.join(" ");
            for whole in [line.as_str(), &text(FeatureText::LensProfileRefused(reason))] {
                assert!(said.contains(whole), "{language}: {whole}");
            }
        }
    }
}
