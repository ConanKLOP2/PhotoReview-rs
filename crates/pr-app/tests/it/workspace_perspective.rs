//! The Perspective panel of Develop. Rust-only, no C# counterpart. Fake edit source and renderer; the save delay is a
//! job the test runs.

use crate::support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::localization::batch_edit_texts;
use pr_app::menus::edit::EditAction;
use pr_app::viewmodels::edit::LookField;
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::crop::CropPart;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{PANEL_WIDTH, WorkspaceModule, compute};
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SLIDER_KNOB_WIDTH, SceneItem};
use pr_core::edit::preset::PresetValues;
use pr_core::edit::recipe::{EditRecipe, Perspective};
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::LookError;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

const FIELDS: [LookField; 6] = [
    LookField::PerspVertical,
    LookField::PerspHorizontal,
    LookField::PerspAspect,
    LookField::PerspScale,
    LookField::PerspOffsetX,
    LookField::PerspOffsetY,
];
/// The values set on the screen, in the order of [`FIELDS`].
const SCREEN: [i32; 6] = [100, 200, 30, 40, 50, 60];
/// The size of the fake photo.
const PHOTO_SIZE: (i32, i32) = (6000, 4000);

/// The edits in memory, by file name, and how often one was saved.
#[derive(Default)]
struct FakeStore {
    recipes: Mutex<HashMap<String, EditRecipe>>,
    saves: Mutex<usize>,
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
        *lock(&self.saves) += 1;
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

/// Develop open on the first of two photos in the workspace layout; `recipe` is stored for it.
fn editing_with(recipe: EditRecipe) -> (MainEnv, Arc<FakeStore>) {
    let mut env = MainEnv::new();
    let store = Arc::new(FakeStore::default());
    lock(&store.recipes).insert("a.jpg".to_owned(), recipe);
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.clone()))))
    });
    env.vm.set_develop(Arc::clone(&store) as Arc<dyn EditSource>, renderer);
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
    (env, store)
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

fn turn(env: &mut MainEnv, turns: i32) {
    let (photo, epoch) = target(env);
    env.vm.edit_turn(&photo, epoch, turns);
}

fn shown(env: &MainEnv) -> [i32; 6] {
    let recipe = recipe(env);
    FIELDS.map(|field| field.value(&recipe))
}

fn stored(env: &MainEnv) -> [i32; 6] {
    let values = recipe(env).geometry.perspective;
    [
        i32::from(values.vertical),
        i32::from(values.horizontal),
        i32::from(values.aspect),
        i32::from(values.scale),
        i32::from(values.offset_x),
        i32::from(values.offset_y),
    ]
}

fn tilted() -> EditRecipe {
    let mut recipe = EditRecipe::default();
    recipe.geometry.perspective = Perspective {
        vertical: 500,
        aspect: 10,
        offset_x: -20,
        ..Perspective::default()
    };
    recipe
}

fn snapshot(env: &MainEnv, kind: PanelKind) -> PanelSnapshot {
    panels::read(kind, &env.vm, &ShellSnapshot::default())
}

fn items(env: &MainEnv, language: &str) -> Vec<SceneItem> {
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: PANEL_WIDTH,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(PanelKind::Perspective.owner(), area, language);
    panels::build(&snapshot(env, PanelKind::Perspective), &mut builder);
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

fn sliders(env: &MainEnv) -> Vec<SceneItem> {
    items(env, "en")
        .into_iter()
        .filter(|item| matches!(item.kind, ItemKind::Slider { .. }))
        .collect()
}

/// Runs what `outcome` on the panel on screen means; false when it means nothing.
fn send(env: &mut MainEnv, shown: &PanelSnapshot, outcome: Outcome, rect: RectD) -> bool {
    let Some(action) = panels::action(&outcome, Some(rect), shown) else {
        return false;
    };
    panels::apply(&mut env.vm, &action);
    true
}

/// The texts of the history, the newest first.
fn history(env: &MainEnv) -> Vec<String> {
    let PanelSnapshot::History(history) = snapshot(env, PanelKind::History) else {
        panic!("history snapshot");
    };
    history.rows.into_iter().map(|row| row.text).collect()
}

#[test]
fn the_rows_show_degrees_and_percent_in_both_languages() {
    let (mut env, _) = editing_with(EditRecipe::default());
    assert_eq!(
        texts(&env, "en"),
        [
            "Perspective",
            "Vertical 0.00°",
            "Horizontal 0.00°",
            "Aspect 0",
            "Scale 100%",
            "Offset X 0",
            "Offset Y 0",
        ]
    );
    for (field, value) in FIELDS.into_iter().zip([125, -9000, 10, 500, -500, 5]) {
        set(&mut env, field, value);
    }
    assert_eq!(shown(&env), [125, -2500, 10, 100, -100, 5], "the limits");
    env.format.use_language(true);
    assert_eq!(
        texts(&env, "vi"),
        [
            "Phối cảnh",
            "Dọc +1.25°",
            "Ngang -25.00°",
            "Tỷ lệ khung +10",
            "Phóng 200%",
            "Dời ngang -100",
            "▸ Dời dọc +5",
        ]
    );
    set(&mut env, LookField::PerspScale, -5);
    assert_eq!(LookField::PerspScale.value(&recipe(&env)), 0);
}

#[test]
fn the_offsets_wait_for_a_moved_picture() {
    let (mut env, _) = editing_with(EditRecipe::default());
    let enabled = |env: &MainEnv| -> Vec<bool> { sliders(env).into_iter().map(|item| item.enabled).collect() };
    assert_eq!(enabled(&env), [true, true, true, true, false, false]);
    set(&mut env, LookField::PerspOffsetX, 40);
    assert_eq!(recipe(&env), EditRecipe::default());
    assert_eq!(steps(&env), None);

    for field in &FIELDS[..4] {
        set(&mut env, *field, 10);
        assert_eq!(enabled(&env), [true; 6], "{field:?}");
        set(&mut env, LookField::PerspOffsetX, 40);
        set(&mut env, *field, 0);
        assert_eq!(recipe(&env), EditRecipe::default(), "{field:?}");
    }
}

#[test]
fn the_sliders_act_by_mouse() {
    let (mut env, _) = editing_with(EditRecipe::default());
    let shown_now = snapshot(&env, PanelKind::Perspective);
    let item = sliders(&env).remove(0);
    let at = PointD {
        x: item.rect.x + SLIDER_KNOB_WIDTH / 2.0 + 0.75 * (item.rect.width - SLIDER_KNOB_WIDTH),
        y: item.rect.y + 1.0,
    };
    let click = Outcome::Click {
        id: item.id,
        at,
        ctrl: false,
        shift: false,
    };
    assert!(send(&mut env, &shown_now, click, item.rect));
    assert_eq!(LookField::PerspVertical.value(&recipe(&env)), 1250);

    let shown_now = snapshot(&env, PanelKind::Perspective);
    assert!(send(&mut env, &shown_now, Outcome::DoubleClick(item.id), item.rect));
    assert_eq!(recipe(&env), EditRecipe::default());
}

#[test]
fn a_turned_photo_changes_the_stored_value_behind_what_is_seen() {
    // Turns, then the values stored for those of `SCREEN`.
    for (turns, expected) in [
        (0, [100, 200, 30, 40, 50, 60]),
        (1, [-200, 100, -30, 40, 60, -50]),
        (2, [-100, -200, 30, 40, -50, -60]),
        (3, [200, -100, -30, 40, -60, 50]),
    ] {
        let mut start = EditRecipe::default();
        start.geometry.turns = turns;
        let (mut env, _) = editing_with(start);
        for (field, value) in FIELDS.into_iter().zip(SCREEN) {
            set(&mut env, field, value);
        }
        assert_eq!(shown(&env), SCREEN, "{turns}");
        assert_eq!(stored(&env), expected, "{turns}");
    }
}

#[test]
fn a_turn_swaps_the_values_and_four_turns_bring_them_back() {
    let (mut env, _) = editing_with(EditRecipe::default());
    for (field, value) in FIELDS.into_iter().zip(SCREEN) {
        set(&mut env, field, value);
    }
    let kept = recipe(&env);

    turn(&mut env, 1);
    assert_eq!(shown(&env), [200, -100, -30, 40, -60, 50]);
    for _ in 0..3 {
        turn(&mut env, 1);
    }

    assert_eq!(shown(&env), SCREEN);
    assert_eq!(recipe(&env), kept);
}

#[test]
fn an_angle_keeps_the_stored_focal_length_until_both_are_zero() {
    let mut start = tilted();
    start.geometry.perspective.focal = 300;
    let (mut env, _) = editing_with(start);

    set(&mut env, LookField::PerspVertical, 800);
    assert_eq!(recipe(&env).geometry.perspective.focal, 300);
    set(&mut env, LookField::PerspVertical, 0);
    assert_eq!(recipe(&env).geometry.perspective.focal, 0);
}

#[test]
fn the_history_names_one_value_and_reset_all() {
    let (mut env, _) = editing_with(EditRecipe::default());
    set(&mut env, LookField::PerspVertical, 125);
    set(&mut env, LookField::PerspScale, 20);
    set(&mut env, LookField::PerspOffsetX, 30);
    set(&mut env, LookField::PerspScale, 0);
    // The offset goes with the last value that moves the picture: still one change.
    set(&mut env, LookField::PerspVertical, 0);
    assert_eq!(
        history(&env),
        [
            "Perspective vertical 0.00°",
            "Perspective scale 100%",
            "Perspective offset X +30",
            "Perspective scale 120%",
            "Perspective vertical +1.25°",
            "Start",
        ]
    );

    set(&mut env, LookField::PerspAspect, 5);
    set(&mut env, LookField::PerspHorizontal, -50);
    let (photo, folder) = target(&env);
    env.vm.edit_reset_all(&photo, folder);

    assert_eq!(recipe(&env), EditRecipe::default());
    assert_eq!(history(&env)[0], "Reset all");
}

#[test]
fn a_preset_and_a_paste_carry_a_perspective_and_never_take_one_away() {
    let (mut env, _) = editing_with(tilted());
    let (photo, folder) = target(&env);
    let plain = PresetValues {
        exposure: 40,
        ..PresetValues::default()
    };
    env.vm
        .apply_edit_action(&photo, folder, &EditAction::ApplyPreset(plain));
    assert_eq!(recipe(&env).exposure, 40);
    assert_eq!(recipe(&env).geometry, tilted().geometry);

    let mut values = tilted();
    values.geometry.perspective.vertical = -900;
    env.vm
        .apply_edit_action(&photo, folder, &EditAction::ApplyPreset(PresetValues::of(&values)));
    assert_eq!(recipe(&env).geometry, values.geometry);

    env.vm.apply_edit_action(&photo, folder, &EditAction::Copy);
    env.vm.next();
    settle(&mut env);
    let (photo, folder) = target(&env);
    env.vm.apply_edit_action(&photo, folder, &EditAction::Paste);

    assert_eq!(recipe(&env).geometry.perspective, values.geometry.perspective);
}

#[test]
fn the_question_of_a_batch_names_the_perspective_as_kept() {
    for question in [batch_edit_texts::confirm_paste, batch_edit_texts::confirm_preset] {
        assert!(question("en", 2, false).contains("straightening and perspective stay as they are"));
        assert!(question("vi", 2, false).contains("chỉnh nghiêng và phối cảnh được giữ nguyên"));
        assert!(question("en", 2, true).contains("perspective correction is replaced too"));
        assert!(question("vi", 2, true).contains("Phối cảnh cũng được thay"));
    }
}

#[test]
fn a_held_slider_shows_the_grid() {
    let (mut env, _) = editing_with(EditRecipe::default());
    let grid = |env: &MainEnv| {
        let shell = ShellSnapshot {
            photo: RectD {
                x: 0.0,
                y: 0.0,
                width: 600.0,
                height: 400.0,
            },
            ..ShellSnapshot::default()
        };
        let PanelSnapshot::Crop(crop) = panels::read(PanelKind::Crop, &env.vm, &shell) else {
            panic!("crop snapshot");
        };
        crop.grid.is_some()
    };
    assert!(!grid(&env));
    for field in FIELDS {
        let (photo, epoch) = target(&env);
        env.vm.look_drag(&photo, epoch, LookField::PerspScale, 10);
        env.vm.look_drag(&photo, epoch, field, 20);
        assert!(grid(&env), "{field:?}");
        env.vm.edit_drag_end();
        assert!(!grid(&env), "{field:?}");
    }
    let (photo, epoch) = target(&env);
    env.vm.look_drag(&photo, epoch, LookField::GrainAmount, 20);
    assert!(!grid(&env), "grain needs no grid");
}

#[test]
fn the_crop_keeps_its_relative_place_inside_the_corrected_picture() {
    let (mut env, _) = editing_with(EditRecipe::default());
    env.vm.toggle_crop();
    settle(&mut env);
    let (photo, epoch) = target(&env);
    env.vm
        .crop_drag(&photo, epoch, CropPart::at(1, 1), PointD { x: -0.5, y: -0.5 });
    env.vm.edit_drag_end();
    settle(&mut env);
    let crop = recipe(&env).crop.expect("a crop");
    let (_, before) = env.vm.crop_frame().expect("a frame");
    assert_eq!(before, PHOTO_SIZE);

    set(&mut env, LookField::PerspVertical, 1500);
    settle(&mut env);

    let (kept, whole) = env.vm.crop_frame().expect("a frame");
    let whole_look = EditLook {
        crop: None,
        ..EditLook::of(&recipe(&env))
    };
    assert_eq!(whole, whole_look.size(PHOTO_SIZE.0, PHOTO_SIZE.1));
    assert_ne!(whole, before);
    assert_eq!(recipe(&env).crop, Some(crop));
    assert_eq!(kept, crop.rect(whole.0, whole.1));
    assert!(kept.x >= 0 && kept.y >= 0 && kept.x + kept.width <= whole.0 && kept.y + kept.height <= whole.1);
}

#[test]
fn the_panel_follows_the_geometry_in_develop_only() {
    let (mut env, _) = editing_with(EditRecipe::default());
    let visible = |env: &MainEnv| {
        let info = env.vm.workspace_frame_info();
        let client = SizeD {
            width: 1024.0,
            height: 720.0,
        };
        panels::visible(&info.chrome, &compute(client, 1.0, &info.chrome))
    };
    assert!(
        visible(&env)
            .windows(2)
            .any(|pair| pair == [PanelKind::Geometry, PanelKind::Perspective])
    );

    env.vm.show_module(WorkspaceModule::Library);
    settle(&mut env);
    assert!(!visible(&env).contains(&PanelKind::Perspective), "Library");

    env.vm.show_module(WorkspaceModule::Develop);
    env.vm.switch_layout();
    settle(&mut env);
    assert!(!visible(&env).contains(&PanelKind::Perspective), "Classic");
}

#[test]
fn long_values_stay_inside_the_column_in_both_languages() {
    let mut start = EditRecipe::default();
    start.geometry.perspective = Perspective {
        vertical: -2500,
        horizontal: -2500,
        aspect: -100,
        scale: 100,
        offset_x: -100,
        offset_y: -100,
        ..Perspective::default()
    };
    let (env, _) = editing_with(start);
    for language in ["en", "vi"] {
        env.format.use_language(language == "vi");
        let found = items(&env, language);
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
            if let ItemKind::Label { text } = &item.kind {
                let needed = f64::from(u32::try_from(text.chars().count()).expect("short")) * 7.0;
                assert!(needed <= item.rect.width, "{text}");
            }
        }
    }
}
