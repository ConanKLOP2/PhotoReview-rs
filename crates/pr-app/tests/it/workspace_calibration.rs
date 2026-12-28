//! The Calibration panel of Develop. Rust-only, no C# counterpart. Fake edit source and renderer; the save delay is a
//! job the test runs.

use crate::support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::input::primitives::{PointD, RectD};
use pr_app::menus::edit::EditAction;
use pr_app::viewmodels::edit::{LookField, Primary, PrimaryAxis};
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{PANEL_WIDTH, WorkspaceModule};
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SLIDER_KNOB_WIDTH, SceneItem};
use pr_core::edit::preset::PresetValues;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::LookError;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

const DELAY: &str = "PhotoReviewRs.EditDelay";
const RED_HUE: LookField = LookField::Primary(Primary::Red, PrimaryAxis::Hue);
/// The sliders of the panel, top to bottom.
const FIELDS: [LookField; 7] = [
    LookField::ShadowTint,
    RED_HUE,
    LookField::Primary(Primary::Red, PrimaryAxis::Saturation),
    LookField::Primary(Primary::Green, PrimaryAxis::Hue),
    LookField::Primary(Primary::Green, PrimaryAxis::Saturation),
    LookField::Primary(Primary::Blue, PrimaryAxis::Hue),
    LookField::Primary(Primary::Blue, PrimaryAxis::Saturation),
];

/// The edits in memory, by file name.
#[derive(Default)]
struct FakeStore {
    recipes: Mutex<HashMap<String, EditRecipe>>,
}

impl EditSource for FakeStore {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: lock(&self.recipes)
                .get(&MainEnv::leaf(photo))
                .cloned()
                .unwrap_or_default(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        lock(&self.recipes).insert(MainEnv::leaf(photo), handle.recipe.clone());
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

/// Develop open on the first of two photos in the workspace layout.
fn editing() -> MainEnv {
    let mut env = MainEnv::new();
    let store = Arc::new(FakeStore::default());
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.clone()))))
    });
    env.vm.set_develop(store as Arc<dyn EditSource>, renderer);
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    env.vm.set_workspace_store(
        Arc::new(NoWorkspaceFile),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let (folder, _) = env.images("album", &["a.jpg", "b.jpg"]);
    env.open(&folder);
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);
    assert!(env.vm.edit_recipe().is_some());
    env
}

fn target(env: &MainEnv) -> (String, i64) {
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    (photo, env.vm.workspace_revisions().folder)
}

fn recipe(env: &MainEnv) -> EditRecipe {
    env.vm.edit_recipe().expect("a recipe")
}

fn steps(env: &MainEnv) -> Option<(usize, usize)> {
    env.vm.edit_history().map(|(states, at)| (states.len(), at))
}

fn set(env: &mut MainEnv, field: LookField, value: i32) {
    let (photo, epoch) = target(env);
    env.vm.look_set(&photo, epoch, field, value);
}

/// Every value of calibration set, each to its own.
fn calibrated() -> EditRecipe {
    let mut recipe = EditRecipe::default();
    let calibration = &mut recipe.develop.calibration;
    calibration.shadow_tint = 5;
    calibration.red_hue = 10;
    calibration.red_saturation = -20;
    calibration.green_hue = 30;
    calibration.green_saturation = -40;
    calibration.blue_hue = 50;
    calibration.blue_saturation = -60;
    recipe
}

fn snapshot(env: &MainEnv) -> PanelSnapshot {
    panels::read(PanelKind::Calibration, &env.vm, &ShellSnapshot::default())
}

fn items(snapshot: &PanelSnapshot, language: &str) -> Vec<SceneItem> {
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: PANEL_WIDTH,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(PanelKind::Calibration.owner(), area, language);
    panels::build(snapshot, &mut builder);
    builder.finish(false).items
}

fn texts(env: &MainEnv, language: &str) -> Vec<String> {
    items(&snapshot(env), language)
        .into_iter()
        .filter_map(|item| match item.kind {
            ItemKind::Header { text, .. } | ItemKind::Label { text } => Some(text),
            _ => None,
        })
        .collect()
}

fn slider(snapshot: &PanelSnapshot, at: usize) -> SceneItem {
    items(snapshot, "en")
        .into_iter()
        .filter(|item| matches!(item.kind, ItemKind::Slider { .. }))
        .nth(at)
        .expect("a slider")
}

/// A point of the slider where its knob stands for `share` of the range.
fn point(item: &SceneItem, share: f64) -> PointD {
    PointD {
        x: item.rect.x + SLIDER_KNOB_WIDTH / 2.0 + share * (item.rect.width - SLIDER_KNOB_WIDTH),
        y: item.rect.y + 1.0,
    }
}

/// Runs what `outcome` on the scene of `snapshot` means; false when it means nothing.
fn send(env: &mut MainEnv, snapshot: &PanelSnapshot, outcome: Outcome, rect: RectD) -> bool {
    let Some(action) = panels::action(&outcome, Some(rect), snapshot) else {
        return false;
    };
    panels::apply(&mut env.vm, &action);
    true
}

/// The texts of the history, the newest first.
fn history(env: &MainEnv) -> Vec<String> {
    let PanelSnapshot::History(history) = panels::read(PanelKind::History, &env.vm, &ShellSnapshot::default()) else {
        panic!("history snapshot");
    };
    history.rows.into_iter().map(|row| row.text).collect()
}

#[test]
fn every_slider_is_clicked_reset_and_dragged_by_mouse() {
    let mut env = editing();
    for (at, field) in FIELDS.into_iter().enumerate() {
        let shown = snapshot(&env);
        let item = slider(&shown, at);
        let click = Outcome::Click {
            id: item.id,
            at: point(&item, 0.75),
            ctrl: false,
            shift: false,
        };
        assert!(send(&mut env, &shown, click, item.rect));
        assert_eq!(field.value(&recipe(&env)), 50, "{field:?}");

        let shown = snapshot(&env);
        let item = slider(&shown, at);
        assert!(send(&mut env, &shown, Outcome::DoubleClick(item.id), item.rect));
        assert_eq!(recipe(&env), EditRecipe::default(), "{field:?}");

        let held = snapshot(&env);
        let item = slider(&held, at);
        let drag = Outcome::Drag {
            id: item.id,
            from: point(&item, 0.5),
            at: point(&item, 0.25),
        };
        let release = Outcome::DragEnd {
            id: item.id,
            at: point(&item, 0.25),
        };
        let before = steps(&env).map(|(len, _)| len);
        assert!(send(&mut env, &held, drag, item.rect));
        assert!(send(&mut env, &held, release, item.rect));
        assert_eq!(field.value(&recipe(&env)), -50, "{field:?}");
        assert_eq!(steps(&env).map(|(len, _)| len), before.map(|len| len + 1), "{field:?}");
        let (photo, epoch) = target(&env);
        env.vm.look_clear(&photo, epoch, field);
    }
}

#[test]
fn every_value_of_the_recipe_has_its_own_slider() {
    let recipe = calibrated();
    assert_eq!(FIELDS.map(|field| field.value(&recipe)), [5, 10, -20, 30, -40, 50, -60]);
    let built = FIELDS.into_iter().fold(EditRecipe::default(), |built, field| {
        field.set_to(built, field.value(&recipe))
    });
    assert_eq!(built, recipe);
}

#[test]
fn a_held_slider_ends_when_the_panel_is_closed() {
    let mut env = editing();
    let (photo, epoch) = target(&env);
    env.vm.look_drag(&photo, epoch, RED_HUE, 40);

    env.vm.want_panels(&[PanelKind::Calibration]);
    assert_eq!(env.runner.count_of(DELAY), 0);
    env.vm.want_panels(&[PanelKind::Effects]);
    assert_eq!(env.runner.count_of(DELAY), 1);
}

#[test]
fn the_history_names_one_value_with_its_group_and_else_the_panel() {
    let mut env = editing();
    set(&mut env, LookField::ShadowTint, 5);
    set(&mut env, RED_HUE, 10);
    set(&mut env, LookField::Primary(Primary::Blue, PrimaryAxis::Saturation), -7);
    assert_eq!(
        history(&env),
        [
            "Blue primary - Saturation -7",
            "Red primary - Hue +10",
            "Shadow tint +5",
            "Start",
        ]
    );
    env.format.use_language(true);
    assert_eq!(
        history(&env)[..3],
        [
            "Màu gốc lam - Bão hoà -7",
            "Màu gốc đỏ - Sắc độ +10",
            "Ám màu vùng tối +5"
        ]
    );

    let mut env = editing();
    let (photo, folder) = target(&env);
    env.vm.apply_edit_action(
        &photo,
        folder,
        &EditAction::ApplyPreset(PresetValues::of(&calibrated())),
    );
    assert_eq!(history(&env), ["Calibration", "Start"]);
}

#[test]
fn a_copy_and_paste_carries_the_values() {
    let mut env = editing();
    let (photo, folder) = target(&env);
    env.vm.apply_edit_action(
        &photo,
        folder,
        &EditAction::ApplyPreset(PresetValues::of(&calibrated())),
    );
    env.vm.apply_edit_action(&photo, folder, &EditAction::Copy);
    env.vm.next();
    settle(&mut env);
    assert_eq!(recipe(&env), EditRecipe::default());
    let (photo, folder) = target(&env);

    env.vm.apply_edit_action(&photo, folder, &EditAction::Paste);

    assert_eq!(recipe(&env), calibrated());
}

#[test]
fn without_a_photo_there_is_nothing_to_move() {
    let env = MainEnv::new();
    let shown = snapshot(&env);
    assert!(items(&shown, "en").is_empty());
}

#[test]
fn the_shadow_tint_comes_first_and_the_rows_fit_the_column_in_both_languages() {
    let env = editing();
    assert_eq!(
        texts(&env, "en"),
        [
            "Calibration",
            "Shadow tint 0",
            "Red primary",
            "Hue 0",
            "Saturation 0",
            "Green primary",
            "Hue 0",
            "Saturation 0",
            "Blue primary",
            "Hue 0",
            "Saturation 0",
        ]
    );
    env.format.use_language(true);
    assert_eq!(
        texts(&env, "vi"),
        [
            "Hiệu chỉnh màu máy ảnh",
            "Ám màu vùng tối 0",
            "Màu gốc đỏ",
            "Sắc độ 0",
            "Bão hoà 0",
            "Màu gốc lục",
            "Sắc độ 0",
            "Bão hoà 0",
            "Màu gốc lam",
            "Sắc độ 0",
            "Bão hoà 0",
        ]
    );
    for language in ["en", "vi"] {
        env.format.use_language(language == "vi");
        let found = items(&snapshot(&env), language);
        let mut ids: Vec<u32> = found.iter().map(|item| item.id.index).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), found.len(), "{language}");
        for item in &found {
            assert!(
                item.rect.x >= 0.0 && item.rect.right() <= PANEL_WIDTH + 1e-9,
                "{item:?}"
            );
            // An estimate of 7 DIP a character; real fonts are not measured here.
            if let ItemKind::Header { text, .. } | ItemKind::Label { text } = &item.kind {
                let needed = f64::from(u32::try_from(text.chars().count()).expect("short")) * 7.0;
                assert!(needed <= item.rect.width, "{text}");
            }
        }
    }
}
