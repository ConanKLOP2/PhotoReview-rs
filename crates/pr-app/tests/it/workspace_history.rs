//! Redo, jump and the History panel of Develop (step D12). Rust-only, no C# counterpart. Fake edit source and
//! renderer; the save delay is a job the test runs.

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::input::primitives::{PointD, RectD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::menus::edit::EditAction;
use pr_app::viewmodels::edit::EditParam;
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::builder::{PanelBuilder, hashed_index};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::panels::{self, PanelAction, PanelKind, PanelSnapshot, ShellSnapshot, history};
use pr_app::workspace::scene::{ItemKind, WidgetId};
use pr_app::workspace::snapshot::PanelCache;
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

/// Every photo starts unedited; the exposures of the saves, in order.
#[derive(Default)]
struct FakeStore {
    saves: Mutex<Vec<i32>>,
}

impl EditSource for FakeStore {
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

    fn save(&self, _photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        lock(&self.saves).push(handle.recipe.exposure);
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

/// Develop open on the first of two photos in the workspace layout, its recipe read.
fn editing() -> (MainEnv, Arc<FakeStore>) {
    let mut env = MainEnv::new();
    let store = Arc::new(FakeStore::default());
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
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
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert!(env.vm.edit_recipe().is_some());
    (env, store)
}

/// Exposure 0, 10, 20; the current state is 20.
fn two_steps() -> (MainEnv, Arc<FakeStore>) {
    let (mut env, store) = editing();
    env.vm.edit_adjust(1, false);
    env.vm.edit_adjust(1, false);
    (env, store)
}

fn toned(exposure: i32) -> EditRecipe {
    EditRecipe {
        exposure,
        ..EditRecipe::default()
    }
}

fn exposure(env: &MainEnv) -> Option<i32> {
    env.vm.edit_recipe().map(|recipe| recipe.exposure)
}

/// The exposures of the states and the current index.
fn states(env: &MainEnv) -> Option<(Vec<i32>, usize)> {
    env.vm
        .edit_history()
        .map(|(states, at)| (states.iter().map(|state| state.exposure).collect(), at))
}

/// What a row of the panel captures.
fn target(env: &MainEnv) -> (String, i64) {
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    (photo, env.vm.workspace_revisions().folder)
}

fn jump(env: &mut MainEnv, state: usize, expected: EditRecipe) {
    let (photo, epoch) = target(env);
    env.vm.edit_jump(&photo, epoch, state, expected);
}

fn panel(env: &MainEnv) -> history::Snapshot {
    let PanelSnapshot::History(snapshot) = panels::read(PanelKind::History, &env.vm, &ShellSnapshot::default()) else {
        panic!("history snapshot");
    };
    snapshot
}

/// The texts of the rows, the newest first, the current one with a `*`.
fn rows(env: &MainEnv) -> Vec<String> {
    panel(env)
        .rows
        .iter()
        .map(|row| {
            let mark = if row.current { "*" } else { "" };
            format!("{mark}{}", row.text)
        })
        .collect()
}

#[test]
fn the_panel_lists_the_newest_step_first_and_marks_the_current_one() {
    let (mut env, _) = editing();
    assert!(rows(&env).is_empty(), "no step, no panel");

    env.vm.edit_adjust(1, false);
    env.vm.edit_adjust(1, false);
    env.vm.edit_undo();

    assert_eq!(rows(&env), ["Exposure +0.20", "*Exposure +0.10", "Start"]);
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 250.0,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(PanelKind::History.owner(), area, "en");
    panels::build(&PanelSnapshot::History(panel(&env)), &mut builder);
    let items: Vec<(String, bool)> = builder
        .finish(false)
        .items
        .into_iter()
        .filter_map(|item| match item.kind {
            ItemKind::Header { text, .. } => Some((text, false)),
            ItemKind::Button { text, active } => Some((text, active)),
            _ => None,
        })
        .collect();
    let expected = [
        ("History", false),
        ("Exposure +0.20", false),
        ("Exposure +0.10", true),
        ("Start", false),
    ]
    .map(|(text, active)| (text.to_owned(), active));
    assert_eq!(items, expected);
}

#[test]
fn a_row_says_what_changed() {
    let (mut env, _) = editing();
    env.vm.edit_adjust(1, false);
    env.vm.toggle_crop();
    let (photo, epoch) = target(&env);
    env.vm.edit_set(&photo, epoch, EditParam::CropRatio, 1);
    env.vm.edit_set(&photo, epoch, EditParam::CropSize, 900);
    // Esc gives the old crop back.
    env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    let both = EditRecipe {
        contrast: 20,
        tint: 5,
        ..toned(10)
    };
    env.vm
        .apply_edit_action(&photo, epoch, &EditAction::ApplyPreset(PresetValues::of(&both)));
    env.vm.edit_reset_all(&photo, epoch);

    assert_eq!(
        rows(&env),
        [
            "*Reset all",
            "Several settings",
            "Crop",
            "Crop size 90.0%",
            "Crop ratio 1:1",
            "Exposure +0.10",
            "Start",
        ]
    );
}

#[test]
fn a_turn_is_named_by_its_direction() {
    let (mut env, _) = editing();
    let (photo, epoch) = target(&env);
    for turns in [1, -1, 2] {
        env.vm.edit_turn(&photo, epoch, turns);
    }

    assert_eq!(rows(&env), ["*Rotate 180°", "Rotate left", "Rotate right", "Start"]);
}

#[test]
fn a_straighten_step_is_named_with_its_angle() {
    let (mut env, _) = editing();
    let (photo, epoch) = target(&env);
    env.vm.edit_set(&photo, epoch, EditParam::Straighten, -120);

    assert_eq!(rows(&env), ["*Straighten -1.20°", "Start"]);
}

#[test]
fn one_value_back_at_neutral_is_not_a_reset() {
    let (mut env, _) = editing();
    env.vm.edit_adjust(1, false);
    env.vm.edit_adjust(-1, false);

    assert_eq!(rows(&env), ["*Exposure 0.00", "Exposure +0.10", "Start"]);
}

#[test]
fn a_change_of_the_tone_curve_is_named() {
    let (mut env, _) = editing();
    let (photo, epoch) = target(&env);
    env.vm.edit_set(&photo, epoch, EditParam::CurveLow, 20);
    // Back to a neutral recipe: still the point, not a reset.
    env.vm.edit_set(&photo, epoch, EditParam::CurveLow, 0);
    let mut two_points = EditRecipe::default();
    two_points.develop.curve = [10, -10, 0];
    env.vm
        .apply_edit_action(&photo, epoch, &EditAction::ApplyPreset(PresetValues::of(&two_points)));
    env.vm.edit_reset_all(&photo, epoch);

    assert_eq!(
        rows(&env),
        ["*Reset all", "Tone curve", "Curve 25% 0", "Curve 25% +20", "Start"]
    );
}

#[test]
fn a_change_of_sharpening_or_the_vignette_is_named() {
    let (mut env, _) = editing();
    let (photo, epoch) = target(&env);
    env.vm.edit_set(&photo, epoch, EditParam::Sharpen, 40);
    env.vm.edit_set(&photo, epoch, EditParam::SharpenRadius, 5);
    env.vm.edit_set(&photo, epoch, EditParam::NoiseColor, 30);
    env.vm.edit_set(&photo, epoch, EditParam::VignetteAmount, -20);

    assert_eq!(
        rows(&env),
        [
            "*Vignette -20",
            "Colour noise reduction 30",
            "Sharpening radius 1.5 px",
            "Sharpening 40",
            "Start",
        ]
    );
}

#[test]
fn redo_walks_forward_again_and_a_new_change_ends_it() {
    let (mut env, store) = two_steps();
    env.vm.edit_undo();
    env.vm.edit_undo();

    env.vm.apply_workspace_command(ReviewCommand::EDIT_REDO);
    assert_eq!(exposure(&env), Some(10));
    env.vm.edit_redo();
    assert_eq!(exposure(&env), Some(20));
    env.vm.edit_redo();
    assert_eq!(exposure(&env), Some(20));
    assert_eq!(env.vm.status_text(), "Nothing left to redo");
    settle(&mut env);
    assert_eq!(lock(&store.saves).last(), Some(&20));

    env.vm.edit_undo();
    env.vm.edit_adjust(-1, false);
    env.vm.edit_redo();
    assert_eq!(states(&env), Some((vec![0, 10, 0], 2)));
}

#[test]
fn a_click_on_a_row_jumps_there_without_a_step() {
    let (mut env, store) = two_steps();
    let snapshot = panel(&env);
    let row = &snapshot.rows[1];
    assert_eq!(row.state, 1);
    let click = Outcome::Click {
        id: WidgetId {
            owner: PanelKind::History.owner(),
            index: snapshot.row_index(row),
        },
        at: PointD::default(),
        ctrl: false,
        shift: false,
    };
    let Some(PanelAction::History(action)) = panels::action(&click, None, &PanelSnapshot::History(snapshot.clone()))
    else {
        panic!("no action for {click:?}");
    };

    history::apply(&mut env.vm, &action);

    assert_eq!(states(&env), Some((vec![0, 10, 20], 1)));
    assert_eq!(exposure(&env), Some(10));
    settle(&mut env);
    assert_eq!(lock(&store.saves).last(), Some(&10));
    env.vm.edit_redo();
    assert_eq!(exposure(&env), Some(20));
}

#[test]
fn an_old_row_and_the_current_one_change_nothing() {
    let (mut env, _) = two_steps();
    let (photo, epoch) = target(&env);
    let other = photo.replace("a.jpg", "b.jpg");

    assert!(env.vm.edit_jump(&photo, epoch, 1, toned(99)).is_empty());
    assert!(env.vm.edit_jump(&photo, epoch, 7, toned(10)).is_empty());
    assert!(env.vm.edit_jump(&photo, epoch - 1, 1, toned(10)).is_empty());
    assert!(env.vm.edit_jump(&other, epoch, 1, toned(10)).is_empty());
    assert!(
        env.vm.edit_jump(&photo, epoch, 2, toned(20)).is_empty(),
        "the current state"
    );

    assert_eq!(states(&env), Some((vec![0, 10, 20], 2)));
    assert_eq!(exposure(&env), Some(20));
}

#[test]
fn a_jump_between_equal_values_moves_the_mark() {
    let (mut env, _) = editing();
    env.vm.edit_adjust(1, false);
    env.vm.edit_adjust(-1, false);

    jump(&mut env, 0, toned(0));

    assert_eq!(states(&env), Some((vec![0, 10, 0], 0)));
    env.vm.edit_redo();
    assert_eq!(exposure(&env), Some(10));
}

#[test]
fn a_drag_keeps_the_history_on_screen_and_a_jump_ends_it() {
    let (mut env, _) = two_steps();
    let (photo, epoch) = target(&env);
    env.vm.edit_drag(&photo, epoch, EditParam::Exposure, 50);
    assert_eq!(states(&env), Some((vec![0, 10, 20], 2)));
    assert_eq!(panel(&env).rows.len(), 3);

    // The state the drag began at: the drag becomes a step and the jump goes back.
    jump(&mut env, 2, toned(20));

    assert_eq!(states(&env), Some((vec![0, 10, 20, 50], 2)));
    assert_eq!(exposure(&env), Some(20));
    // The press still held is stale.
    env.vm.edit_drag_end();
    env.vm.edit_redo();
    assert_eq!(exposure(&env), Some(50));
}

#[test]
fn redo_in_mid_drag_keeps_the_drag_as_a_step() {
    let (mut env, _) = two_steps();
    env.vm.edit_undo();
    let (photo, epoch) = target(&env);
    env.vm.edit_drag(&photo, epoch, EditParam::Exposure, 50);

    env.vm.edit_redo();

    assert_eq!(states(&env), Some((vec![0, 10, 50], 2)));
    assert_eq!(exposure(&env), Some(50));
}

#[test]
fn a_jump_works_with_the_crop_frame_open() {
    let (mut env, _) = two_steps();
    env.vm.toggle_crop();

    jump(&mut env, 0, toned(0));

    assert!(env.vm.is_cropping());
    assert_eq!(exposure(&env), Some(0));
    assert_eq!(states(&env), Some((vec![0, 10, 20], 0)));
}

#[test]
fn escape_after_a_move_with_the_crop_frame_open_adds_no_step() {
    type Move = fn(&mut MainEnv);
    let moves: [(Move, Move); 3] = [
        (|_| {}, |env| jump(env, 0, toned(0))),
        (
            |_| {},
            |env| {
                env.vm.edit_undo();
                env.vm.edit_undo();
            },
        ),
        (
            |env| {
                env.vm.edit_undo();
                env.vm.edit_undo();
            },
            |env| {
                env.vm.edit_redo();
            },
        ),
    ];
    for (case, (before_frame, in_frame)) in moves.into_iter().enumerate() {
        let (mut env, _) = editing();
        let (photo, epoch) = target(&env);
        env.vm.edit_set(&photo, epoch, EditParam::CropRatio, 1);
        env.vm.edit_set(&photo, epoch, EditParam::Exposure, 10);
        let all = env.vm.edit_history().map(|(states, _)| states.to_vec());
        before_frame(&mut env);
        env.vm.toggle_crop();
        in_frame(&mut env);
        let walked = env.vm.edit_recipe();

        env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);

        assert!(!env.vm.is_cropping(), "case {case}");
        assert_eq!(env.vm.edit_recipe(), walked, "case {case}");
        assert_eq!(
            env.vm.edit_history().map(|(states, _)| states.to_vec()),
            all,
            "case {case}"
        );
    }
}

#[test]
fn escape_cancels_the_crop_made_under_the_frame_also_after_an_undo_among_those_steps() {
    type Step = fn(&mut MainEnv, &str, i64);
    let size: Step = |env, photo, epoch| {
        env.vm.edit_set(photo, epoch, EditParam::CropSize, 900);
    };
    let nothing: Step = |_, _, _| {};
    // Before the frame, and under it.
    let cases: [(Step, Step); 3] = [
        (nothing, |env, photo, epoch| {
            env.vm.edit_set(photo, epoch, EditParam::CropSize, 900);
            env.vm.edit_set(photo, epoch, EditParam::CropSize, 500);
            env.vm.edit_undo();
        }),
        (nothing, |env, photo, epoch| {
            env.vm.edit_set(photo, epoch, EditParam::CropSize, 900);
            env.vm.edit_set(photo, epoch, EditParam::Exposure, 10);
            env.vm.edit_undo();
        }),
        // Back past the frame's opening, then new steps there.
        (size, |env, photo, epoch| {
            env.vm.edit_undo();
            env.vm.edit_set(photo, epoch, EditParam::CropSize, 500);
            env.vm.edit_set(photo, epoch, EditParam::CropSize, 300);
            env.vm.edit_undo();
        }),
    ];
    for (case, (before_frame, in_frame)) in cases.into_iter().enumerate() {
        let (mut env, _) = editing();
        let (photo, epoch) = target(&env);
        before_frame(&mut env, &photo, epoch);
        env.vm.toggle_crop();
        in_frame(&mut env, &photo, epoch);
        assert!(
            env.vm.edit_recipe().is_some_and(|recipe| recipe.crop.is_some()),
            "case {case}"
        );

        env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);

        assert!(!env.vm.is_cropping(), "case {case}");
        assert_eq!(
            env.vm.edit_recipe().map(|recipe| recipe.crop),
            Some(None),
            "case {case}"
        );
    }
}

#[test]
fn outside_develop_there_is_no_history_and_redo_does_nothing() {
    let (mut env, _) = two_steps();
    env.vm.edit_undo();
    let (photo, epoch) = target(&env);
    env.vm.toggle_edit_mode();
    settle(&mut env);

    assert!(panel(&env).rows.is_empty());
    assert!(env.vm.edit_redo().is_empty());
    assert!(env.vm.edit_jump(&photo, epoch, 0, toned(0)).is_empty());
}

/// A click on the row with this item index.
fn click(index: u32) -> Outcome {
    Outcome::Click {
        id: WidgetId {
            owner: PanelKind::History.owner(),
            index,
        },
        at: PointD::default(),
        ctrl: false,
        shift: false,
    }
}

#[test]
fn a_row_id_is_the_hash_of_the_photo_state_and_recipe() {
    let (mut env, _) = two_steps();
    let snapshot = panel(&env);
    assert_eq!(snapshot.rows.len(), 3);
    for row in &snapshot.rows {
        let expected = hashed_index(&format!("{}\n{}\n{:?}", snapshot.photo, row.state, row.recipe), 1 << 31);
        assert_eq!(snapshot.row_index(row), expected);
    }
    let old = snapshot.row_index(&snapshot.rows[0]);

    // The kept index is the answer: the recipe is not printed again.
    let mut copy = snapshot.rows[0].clone();
    copy.recipe.exposure += 1;
    assert_eq!(snapshot.row_index(&copy), old);

    // Another recipe takes the place of the newest state.
    env.vm.edit_undo();
    env.vm.edit_adjust(-1, false);
    let after = panel(&env);
    assert_eq!(after.rows[0].state, snapshot.rows[0].state);
    assert_ne!(after.rows[0].recipe, snapshot.rows[0].recipe);
    assert_ne!(after.row_index(&after.rows[0]), old);
    let after = PanelSnapshot::History(after);
    assert_eq!(panels::action(&click(old), None, &after), None);
}

#[test]
fn snapshots_compare_by_their_values_whether_or_not_the_ids_were_asked() {
    let (env, _) = two_steps();
    let asked = panel(&env);
    let fresh = panel(&env);
    for row in &asked.rows {
        asked.row_index(row);
    }
    assert!(asked.rows.iter().all(history::Row::id_known));
    assert!(!fresh.rows.iter().any(history::Row::id_known));
    assert_eq!(asked, fresh);
    assert_eq!(fresh, asked);

    let changes: [fn(&mut history::Row); 4] = [
        |row| row.state += 1,
        |row| row.recipe.exposure += 1,
        |row| row.text.push('!'),
        |row| row.current = !row.current,
    ];
    for (case, change) in changes.into_iter().enumerate() {
        let mut other = fresh.clone();
        change(&mut other.rows[0]);
        assert_ne!(asked, other, "case {case}");
    }
}

#[test]
fn a_refresh_with_an_unchanged_history_keeps_the_row_ids() {
    let (mut env, _) = two_steps();
    let visible = [PanelKind::History, PanelKind::Develop];
    let shell = ShellSnapshot::default();
    let mut cache = PanelCache::default();
    let known = |cache: &PanelCache| -> Vec<bool> {
        let Some(PanelSnapshot::History(snapshot)) = cache.get(PanelKind::History) else {
            panic!("history snapshot");
        };
        snapshot.rows.iter().map(history::Row::id_known).collect()
    };
    let build = |cache: &PanelCache| {
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 250.0,
            height: 600.0,
        };
        let mut builder = PanelBuilder::new(PanelKind::History.owner(), area, "en");
        panels::build(cache.get(PanelKind::History).expect("history slot"), &mut builder);
    };
    assert!(cache.refresh(&env.vm, &shell, &visible));
    assert_eq!(known(&cache), [false; 3]);
    build(&cache);
    assert_eq!(known(&cache), [true; 3]);

    // A drag step changes the sliders and nothing of the history, which is not read again.
    let (photo, epoch) = target(&env);
    env.vm.edit_drag(&photo, epoch, EditParam::Exposure, 50);
    assert!(cache.refresh(&env.vm, &shell, &visible));
    assert_eq!(cache.reads(PanelKind::History), 1);
    assert_eq!(known(&cache), [true; 3]);

    // The drag ends as a new step.
    env.vm.edit_drag_end();
    assert!(cache.refresh(&env.vm, &shell, &visible));
    assert_eq!(cache.reads(PanelKind::History), 2);
    assert_eq!(known(&cache), [false; 4]);
}

#[test]
fn every_change_of_the_history_is_read() {
    let (mut env, _) = editing();
    let visible = [PanelKind::History];
    let shell = ShellSnapshot::default();
    let mut cache = PanelCache::default();
    type Step = fn(&mut MainEnv);
    let steps: [Step; 10] = [
        |env| {
            env.vm.edit_adjust(1, false);
        },
        |env| {
            env.vm.edit_adjust(1, false);
        },
        |env| {
            env.vm.edit_undo();
        },
        |env| {
            env.vm.edit_redo();
        },
        |env| jump(env, 0, toned(0)),
        |env| {
            env.vm.edit_adjust(-1, false);
        },
        |env| {
            let (photo, epoch) = target(env);
            env.vm.edit_reset_all(&photo, epoch);
        },
        |env| {
            env.vm.toggle_edit_mode();
            settle(env);
        },
        |env| {
            env.vm.toggle_edit_mode();
            settle(env);
        },
        |env| {
            env.vm.next();
            settle(env);
        },
    ];
    for (case, step) in steps.into_iter().enumerate() {
        step(&mut env);
        cache.refresh(&env.vm, &shell, &visible);
        assert_eq!(
            cache.get(PanelKind::History),
            Some(&PanelSnapshot::History(panel(&env))),
            "case {case}"
        );
    }
}

#[test]
fn an_equal_snapshot_under_a_new_key_is_no_change_and_is_not_read_again() {
    let mut env = MainEnv::new();
    let (first, _) = env.images("album", &["a.jpg"]);
    env.open(&first);
    settle(&mut env);
    let visible = [PanelKind::Presets];
    let shell = ShellSnapshot::default();
    let mut cache = PanelCache::default();
    assert!(cache.refresh(&env.vm, &shell, &visible));
    let generation = cache.generation();
    let key = panels::key(PanelKind::Presets, &env.vm.workspace_revisions());

    // Outside Develop the presets show nothing, in any folder.
    let (second, _) = env.images("other", &["b.jpg"]);
    env.open(&second);
    settle(&mut env);
    assert_ne!(panels::key(PanelKind::Presets, &env.vm.workspace_revisions()), key);

    assert!(!cache.refresh(&env.vm, &shell, &visible));
    assert_eq!(cache.generation(), generation);
    assert_eq!(cache.reads(PanelKind::Presets), 2);
    assert!(!cache.refresh(&env.vm, &shell, &visible));
    assert_eq!(cache.reads(PanelKind::Presets), 2);
}
