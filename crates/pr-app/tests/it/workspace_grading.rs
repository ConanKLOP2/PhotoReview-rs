//! The Colour grading panel and the grain sliders of the Effects panel. Rust-only, no C# counterpart. Fake edit source
//! and renderer; the save delay is a job the test runs.

use crate::support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::menus::edit::EditAction;
use pr_app::viewmodels::edit::{GradeAxis, GradeRange, KeyValue, LookField};
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{PANEL_WIDTH, WorkspaceModule, compute};
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SLIDER_KNOB_WIDTH, SceneItem};
use pr_core::edit::preset::PresetValues;
use pr_core::edit::recipe::{EditRecipe, Grain};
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
const SHADOW_HUE: LookField = LookField::Grade(GradeRange::Shadows, GradeAxis::Hue);
const SHADOW_SATURATION: LookField = LookField::Grade(GradeRange::Shadows, GradeAxis::Saturation);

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

/// Grain of `amount` with the seed of the fake picture, whose hash is all zeros.
fn grained(amount: i8) -> EditRecipe {
    let mut recipe = EditRecipe::default();
    recipe.develop.grain = Grain {
        amount,
        seed: 1,
        ..Grain::default()
    };
    recipe
}

fn graded() -> EditRecipe {
    let mut recipe = grained(30);
    recipe.develop.grading.hue[0] = 200;
    recipe.develop.grading.saturation[0] = 30;
    recipe.develop.grading.luminance[3] = -10;
    recipe.develop.grading.blending = 20;
    recipe.develop.grading.balance = -40;
    recipe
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

fn drag(env: &mut MainEnv, field: LookField, value: i32) {
    let (photo, epoch) = target(env);
    env.vm.look_drag(&photo, epoch, field, value);
}

fn snapshot(env: &MainEnv, kind: PanelKind) -> PanelSnapshot {
    panels::read(kind, &env.vm, &ShellSnapshot::default())
}

fn items(snapshot: &PanelSnapshot, kind: PanelKind, language: &str) -> Vec<SceneItem> {
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: PANEL_WIDTH,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(kind.owner(), area, language);
    panels::build(snapshot, &mut builder);
    builder.finish(false).items
}

/// The section title, the rows and the buttons, top to bottom.
fn texts(env: &MainEnv, kind: PanelKind, language: &str) -> Vec<String> {
    items(&snapshot(env, kind), kind, language)
        .into_iter()
        .filter_map(|item| match item.kind {
            ItemKind::Header { text, .. } | ItemKind::Label { text } | ItemKind::Button { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

fn slider(snapshot: &PanelSnapshot, kind: PanelKind, at: usize) -> SceneItem {
    items(snapshot, kind, "en")
        .into_iter()
        .filter(|item| matches!(item.kind, ItemKind::Slider { .. }))
        .nth(at)
        .expect("a slider")
}

fn button(snapshot: &PanelSnapshot, name: &str) -> SceneItem {
    items(snapshot, PanelKind::Grading, "en")
        .into_iter()
        .find(|item| matches!(&item.kind, ItemKind::Button { text, .. } if text.starts_with(name)))
        .expect("the tab")
}

/// A point of the slider where its knob stands for `share` of the range.
fn point(item: &SceneItem, share: f64) -> PointD {
    PointD {
        x: item.rect.x + SLIDER_KNOB_WIDTH / 2.0 + share * (item.rect.width - SLIDER_KNOB_WIDTH),
        y: item.rect.y + 1.0,
    }
}

fn click(item: &SceneItem, share: f64) -> Outcome {
    Outcome::Click {
        id: item.id,
        at: point(item, share),
        ctrl: false,
        shift: false,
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

fn click_tab(env: &mut MainEnv, name: &str) {
    let shown = snapshot(env, PanelKind::Grading);
    let tab = button(&shown, name);
    assert!(send(env, &shown, click(&tab, 0.5), tab.rect));
}

/// The texts of the history, the newest first.
fn history(env: &MainEnv) -> Vec<String> {
    let PanelSnapshot::History(history) = snapshot(env, PanelKind::History) else {
        panic!("history snapshot");
    };
    history.rows.into_iter().map(|row| row.text).collect()
}

#[test]
fn every_slider_is_set_dragged_cancelled_and_cleared_one_step_each() {
    for field in LookField::ALL {
        let start = match field {
            LookField::GrainSize | LookField::GrainRoughness => grained(30),
            // An offset needs a picture that is moved.
            LookField::PerspOffsetX | LookField::PerspOffsetY => {
                let mut recipe = EditRecipe::default();
                recipe.geometry.perspective.scale = 20;
                recipe
            }
            _ => EditRecipe::default(),
        };
        let (mut env, _) = editing_with(start.clone());
        let (_, max) = field.range();
        assert_eq!(field.value(&start), field.neutral(), "{field:?}");

        set(&mut env, field, max);
        assert_eq!(field.value(&recipe(&env)), max, "{field:?}");
        assert_eq!(steps(&env), Some((2, 1)), "{field:?}");

        let (photo, epoch) = target(&env);
        env.vm.look_clear(&photo, epoch, field);
        assert_eq!(recipe(&env), start, "{field:?}");
        assert_eq!(steps(&env), Some((3, 2)), "{field:?}");

        drag(&mut env, field, max - 1);
        drag(&mut env, field, max);
        assert_eq!(steps(&env), Some((3, 2)), "held {field:?}");
        env.vm.edit_drag_end();
        assert_eq!(field.value(&recipe(&env)), max, "{field:?}");
        assert_eq!(steps(&env), Some((4, 3)), "{field:?}");

        let kept = recipe(&env);
        drag(&mut env, field, max - 1);
        assert!(env.vm.edit_drag_cancel().is_some(), "{field:?}");
        assert_eq!(recipe(&env), kept, "{field:?}");
        assert_eq!(steps(&env), Some((4, 3)), "{field:?}");
    }
}

#[test]
fn the_sliders_of_both_panels_act_by_mouse() {
    let (mut env, _) = editing_with(EditRecipe::default());
    // Kind, place, field, share of the slider, value.
    let cases = [
        (PanelKind::Grading, 0, SHADOW_HUE, 0.75, 269),
        (PanelKind::Grading, 3, LookField::GradeBlending, 0.75, 75),
        (PanelKind::Grading, 4, LookField::GradeBalance, 0.75, 50),
        (PanelKind::Effects, 3, LookField::GrainAmount, 1.0, 100),
        (PanelKind::Effects, 4, LookField::GrainSize, 0.75, 75),
    ];
    for (kind, at, field, share, value) in cases {
        let shown = snapshot(&env, kind);
        let item = slider(&shown, kind, at);
        assert!(send(&mut env, &shown, click(&item, share), item.rect));
        assert_eq!(field.value(&recipe(&env)), value, "{field:?}");

        let shown = snapshot(&env, kind);
        let item = slider(&shown, kind, at);
        assert!(send(&mut env, &shown, Outcome::DoubleClick(item.id), item.rect));
        assert_eq!(field.value(&recipe(&env)), field.neutral(), "{field:?}");

        let held = snapshot(&env, kind);
        let item = slider(&held, kind, at);
        let drag = Outcome::Drag {
            id: item.id,
            from: point(&item, 0.0),
            at: point(&item, share),
        };
        let release = Outcome::DragEnd {
            id: item.id,
            at: point(&item, share),
        };
        let before = steps(&env).map(|(len, _)| len);
        assert!(send(&mut env, &held, drag, item.rect));
        assert!(send(&mut env, &held, release, item.rect));
        assert_eq!(field.value(&recipe(&env)), value, "{field:?}");
        assert_eq!(steps(&env).map(|(len, _)| len), before.map(|len| len + 1), "{field:?}");
        // The grain sliders under the amount need it.
        if field != LookField::GrainAmount {
            let (photo, epoch) = target(&env);
            env.vm.look_clear(&photo, epoch, field);
        }
    }
}

#[test]
fn a_command_for_another_photo_folder_load_or_gesture_is_refused() {
    let (mut env, _) = editing_with(EditRecipe::default());
    let (photo, epoch) = target(&env);

    assert!(env.vm.look_set("other.jpg", epoch, SHADOW_HUE, 100).is_empty());
    assert!(env.vm.look_drag(&photo, epoch - 1, SHADOW_HUE, 100).is_empty());
    assert!(env.vm.grade_choose(&photo, epoch - 1, GradeRange::Global).is_empty());
    assert_eq!(recipe(&env), EditRecipe::default());
    assert_eq!(env.vm.grade_tab(), GradeRange::Shadows);

    let old = snapshot(&env, PanelKind::Grading);
    env.vm.next();
    settle(&mut env);
    let item = slider(&old, PanelKind::Grading, 0);
    send(&mut env, &old, click(&item, 1.0), item.rect);
    let tab = button(&old, "Global");
    send(&mut env, &old, click(&tab, 0.5), tab.rect);

    assert_eq!(recipe(&env), EditRecipe::default());
    assert_eq!(env.vm.grade_tab(), GradeRange::Shadows);
}

#[test]
fn a_held_slider_ends_when_its_panel_is_closed() {
    for (field, own, other) in [
        (SHADOW_HUE, PanelKind::Grading, PanelKind::Effects),
        (LookField::GrainAmount, PanelKind::Effects, PanelKind::Grading),
    ] {
        let (mut env, _) = editing_with(EditRecipe::default());
        drag(&mut env, field, 40);

        env.vm.want_panels(&[own]);
        assert_eq!(env.runner.count_of(DELAY), 0, "{field:?}");
        env.vm.want_panels(&[other]);
        assert_eq!(env.runner.count_of(DELAY), 1, "{field:?}");
    }
}

#[test]
fn a_tab_change_ends_a_held_slider_of_the_other_tab_only() {
    let (mut env, _) = editing_with(EditRecipe::default());
    drag(&mut env, LookField::GradeBalance, 40);
    click_tab(&mut env, "Midtones");
    assert_eq!(env.runner.count_of(DELAY), 0, "balance is on every tab");
    env.vm.edit_drag_end();

    click_tab(&mut env, "Shadows");
    let held = snapshot(&env, PanelKind::Grading);
    let item = slider(&held, PanelKind::Grading, 0);
    let moved = Outcome::Drag {
        id: item.id,
        from: point(&item, 0.0),
        at: point(&item, 1.0),
    };
    assert!(send(&mut env, &held, moved, item.rect));
    let delays = env.runner.count_of(DELAY);

    click_tab(&mut env, "Midtones");

    assert_eq!(env.runner.count_of(DELAY), delays + 1);
    assert_eq!(steps(&env), Some((3, 2)));
    let release = Outcome::DragEnd {
        id: item.id,
        at: point(&item, 0.0),
    };
    send(&mut env, &held, release, item.rect);
    assert_eq!(SHADOW_HUE.value(&recipe(&env)), 359);
    assert_eq!(steps(&env), Some((3, 2)));
}

#[test]
fn the_tabs_mark_edited_ranges_and_the_shown_one_stays_on_the_next_photo() {
    let (mut env, _) = editing_with(graded());
    assert_eq!(
        texts(&env, PanelKind::Grading, "en"),
        [
            "Colour grading",
            "Shadows •",
            "Midtones",
            "Highlights",
            "Global •",
            "Hue 200",
            "Saturation 30",
            "Luminance 0",
            "Blending 70",
            "Balance -40",
            "Reset section",
        ]
    );
    click_tab(&mut env, "Global");
    assert_eq!(steps(&env), None, "a tab is no step");
    env.format.use_language(true);
    assert_eq!(
        texts(&env, PanelKind::Grading, "vi"),
        [
            "Phân cấp màu",
            "Vùng tối •",
            "Trung gian",
            "Vùng sáng",
            "Toàn ảnh •",
            "Tông màu 0",
            "Bão hoà 0",
            "Độ sáng -10",
            "Hoà trộn 70",
            "Cân bằng -40",
            "Đặt lại mục này",
        ]
    );

    env.vm.next();
    settle(&mut env);

    assert_eq!(env.vm.grade_tab(), GradeRange::Global);
}

#[test]
fn the_grain_rows_follow_the_vignette_and_wait_for_an_amount() {
    let (mut env, _) = editing_with(EditRecipe::default());
    assert_eq!(
        texts(&env, PanelKind::Effects, "en")[4..],
        ["Grain", "Amount 0", "Size 25", "Roughness 50", "Reset section"]
    );
    env.format.use_language(true);
    assert_eq!(
        texts(&env, PanelKind::Effects, "vi")[4..],
        ["Hạt phim", "Lượng 0", "Cỡ 25", "Độ thô 50", "Đặt lại mục này"]
    );
    let enabled = |env: &MainEnv| -> Vec<bool> {
        items(&snapshot(env, PanelKind::Effects), PanelKind::Effects, "en")
            .into_iter()
            .filter(|item| matches!(item.kind, ItemKind::Slider { .. }))
            .map(|item| item.enabled)
            .collect()
    };
    assert_eq!(enabled(&env)[3..], [true, false, false]);
    set(&mut env, LookField::GrainSize, 80);
    assert_eq!(recipe(&env), EditRecipe::default(), "no grain, no size");

    set(&mut env, LookField::GrainAmount, 40);
    assert_eq!(enabled(&env)[3..], [true, true, true]);
    set(&mut env, LookField::GrainSize, 80);
    set(&mut env, LookField::GrainAmount, 0);
    assert_eq!(recipe(&env), EditRecipe::default());
    set(&mut env, LookField::GrainAmount, 40);
    assert_eq!(recipe(&env), grained(40));
}

#[test]
fn reset_all_gives_the_default_and_a_paste_and_a_preset_carry_the_values() {
    for preset in [false, true] {
        let (mut env, _) = editing_with(graded());
        let (photo, folder) = target(&env);
        env.vm.apply_edit_action(&photo, folder, &EditAction::Copy);
        env.vm.next();
        settle(&mut env);
        assert_eq!(recipe(&env), EditRecipe::default());
        let (photo, folder) = target(&env);

        let action = if preset {
            EditAction::ApplyPreset(PresetValues::of(&graded()))
        } else {
            EditAction::Paste
        };
        env.vm.apply_edit_action(&photo, folder, &action);
        assert_eq!(recipe(&env), graded(), "preset {preset}");

        env.vm.edit_reset_all(&photo, folder);
        assert_eq!(recipe(&env), EditRecipe::default(), "preset {preset}");
    }
}

#[test]
fn the_history_names_one_value_and_else_the_group() {
    let (mut env, _) = editing_with(EditRecipe::default());
    set(&mut env, SHADOW_HUE, 210);
    set(&mut env, SHADOW_SATURATION, 40);
    let (photo, folder) = target(&env);
    env.vm.edit_reset_all(&photo, folder);
    set(&mut env, LookField::GradeBalance, 10);
    assert_eq!(
        history(&env),
        [
            "Balance +10",
            "Reset all",
            "Shadows saturation 40",
            "Shadows hue 210",
            "Start",
        ]
    );

    let (mut env, _) = editing_with(EditRecipe::default());
    set(&mut env, LookField::GrainAmount, 30);
    set(&mut env, LookField::GrainSize, 40);
    set(&mut env, LookField::GrainAmount, 0);
    assert_eq!(
        history(&env),
        ["Grain amount 0", "Grain size 40", "Grain amount 30", "Start"]
    );
}

#[test]
fn the_history_names_several_values_of_a_preset() {
    let mut two_grades = EditRecipe::default();
    two_grades.develop.grading.hue[1] = 100;
    two_grades.develop.grading.saturation[1] = 20;
    let mut two_of_grain = grained(20);
    two_of_grain.develop.grain.size = 15;
    let mut mixed = two_grades.clone();
    mixed.exposure = 10;
    for (values, name) in [
        (two_grades, "Colour grading"),
        (two_of_grain, "Grain"),
        (mixed, "Several settings"),
    ] {
        let (mut env, _) = editing_with(EditRecipe::default());
        let (photo, folder) = target(&env);
        env.vm
            .apply_edit_action(&photo, folder, &EditAction::ApplyPreset(PresetValues::of(&values)));
        assert_eq!(history(&env), [name, "Start"]);
    }
}

#[test]
fn the_grading_panel_is_in_develop_after_the_colour_mix_only() {
    let (mut env, _) = editing_with(EditRecipe::default());
    let shown = |env: &MainEnv| {
        let info = env.vm.workspace_frame_info();
        let client = SizeD {
            width: 1024.0,
            height: 720.0,
        };
        panels::visible(&info.chrome, &compute(client, 1.0, &info.chrome))
    };
    assert!(
        shown(&env)
            .windows(2)
            .any(|pair| pair == [PanelKind::ColourMix, PanelKind::Grading])
    );

    env.vm.show_module(WorkspaceModule::Library);
    settle(&mut env);
    assert!(!shown(&env).contains(&PanelKind::Grading), "Library");

    env.vm.show_module(WorkspaceModule::Develop);
    env.vm.switch_layout();
    settle(&mut env);
    assert!(!shown(&env).contains(&PanelKind::Grading), "Classic");
}

#[test]
fn the_items_of_both_panels_are_inside_the_column_with_ids_of_their_own() {
    let (env, _) = editing_with(graded());
    for kind in [PanelKind::Grading, PanelKind::Effects] {
        for language in ["en", "vi"] {
            env.format.use_language(language == "vi");
            let found = items(&snapshot(&env, kind), kind, language);
            let mut ids: Vec<u32> = found.iter().map(|item| item.id.index).collect();
            ids.sort_unstable();
            ids.dedup();
            assert_eq!(ids.len(), found.len(), "{kind:?}");
            for item in &found {
                assert!(
                    item.rect.x >= 0.0 && item.rect.right() <= PANEL_WIDTH + 1e-9,
                    "{item:?}"
                );
                // An estimate of 6 DIP a character; real fonts are not measured here.
                if let ItemKind::Button { text, .. } = &item.kind {
                    let needed = f64::from(u32::try_from(text.chars().count()).expect("short")) * 6.0;
                    assert!(needed <= item.rect.width, "{text}");
                }
            }
            for pair in found.windows(2) {
                let same_line = (pair[0].rect.y - pair[1].rect.y).abs() < 1e-9;
                assert!(!same_line || pair[0].rect.right() <= pair[1].rect.x, "{pair:?}");
            }
        }
    }
}

/// Down until the keys change `field`.
fn choose(env: &mut MainEnv, field: LookField) {
    for _ in 0..KeyValue::walk(false).len() {
        env.vm.edit_select(-1);
    }
    for _ in 0..KeyValue::walk(false).len() {
        if env.vm.chosen_look() == Some(field) {
            break;
        }
        env.vm.edit_select(1);
    }
    assert_eq!(env.vm.chosen_look(), Some(field));
}

fn marked(env: &MainEnv, kind: PanelKind) -> Vec<String> {
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 250.0,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(kind.owner(), area, "en");
    panels::build(&snapshot(env, kind), &mut builder);
    builder
        .finish(false)
        .items
        .into_iter()
        .filter_map(|item| match item.kind {
            ItemKind::Label { text } if text.starts_with('▸') => Some(text),
            _ => None,
        })
        .collect()
}

#[test]
fn the_keys_step_and_reset_a_grading_value_and_its_tab_follows() {
    let (mut env, _) = editing_with(EditRecipe::default());
    let field = LookField::Grade(GradeRange::Highlights, GradeAxis::Saturation);
    choose(&mut env, field);
    assert_eq!(env.vm.grade_tab(), GradeRange::Highlights);
    assert_eq!(env.vm.chosen_param(), None);
    assert_eq!(marked(&env, PanelKind::Grading), ["▸ Saturation 0"]);
    assert!(marked(&env, PanelKind::Develop).is_empty());
    assert_eq!(env.vm.status_text(), "Edit: Highlights saturation 0");

    env.vm.edit_adjust(1, false);
    env.vm.edit_adjust(1, true);
    assert_eq!(field.value(&recipe(&env)), 25);
    assert_eq!(steps(&env), Some((3, 2)));
    env.vm.edit_undo();
    assert_eq!(field.value(&recipe(&env)), 5);

    env.vm.edit_reset(false);
    assert_eq!(recipe(&env), EditRecipe::default());

    // A tab chosen with the pointer takes the chosen value along.
    let (photo, epoch) = target(&env);
    env.vm.grade_choose(&photo, epoch, GradeRange::Midtones);
    assert_eq!(
        env.vm.chosen_look(),
        Some(LookField::Grade(GradeRange::Midtones, GradeAxis::Saturation))
    );
}

#[test]
fn a_slider_used_with_the_pointer_is_what_the_keys_change() {
    let (mut env, _) = editing_with(EditRecipe::default());
    set(&mut env, LookField::GrainAmount, 30);
    assert_eq!(env.vm.chosen_look(), Some(LookField::GrainAmount));
    env.vm.edit_adjust(-1, false);
    assert_eq!(LookField::GrainAmount.value(&recipe(&env)), 25);

    // Back to a parameter, and on to a grain value from there.
    env.vm.edit_select(-1);
    assert_eq!(env.vm.chosen_look(), None);
    assert_eq!(
        env.vm.chosen_param(),
        Some(pr_app::viewmodels::edit::EditParam::VignetteFeather)
    );
    assert!(marked(&env, PanelKind::Effects)[0].starts_with("▸ "));
}

#[test]
fn a_disabled_value_is_not_stepped() {
    let (mut env, _) = editing_with(EditRecipe::default());
    for field in [LookField::GrainSize, LookField::PerspOffsetX] {
        choose(&mut env, field);
        env.vm.edit_adjust(1, true);
        assert_eq!(recipe(&env), EditRecipe::default(), "{field:?}");
    }
    assert_eq!(steps(&env), None);

    choose(&mut env, LookField::PerspVertical);
    env.vm.edit_reset(false);
    env.vm.edit_select(1);
    env.vm.edit_select(-1);
    env.vm.edit_adjust(1, false);
    env.vm.edit_adjust(1, true);
    assert_eq!(LookField::PerspVertical.value(&recipe(&env)), 110);
}

#[test]
fn a_turned_photo_steps_the_perspective_as_seen() {
    let (mut env, _) = editing_with(EditRecipe::default());
    let (photo, epoch) = target(&env);
    env.vm.edit_turn(&photo, epoch, 1);
    choose(&mut env, LookField::PerspVertical);
    env.vm.edit_adjust(1, false);
    let changed = recipe(&env);
    assert_eq!(LookField::PerspVertical.value(&changed), 10);
    assert_ne!(changed.geometry.perspective.horizontal, 0, "stored before the turn");
}
