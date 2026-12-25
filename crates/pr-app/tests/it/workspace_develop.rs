//! The Develop sliders and Before/After on `MainViewModel` (`docs/WORKSPACE-PLAN.md`, W10, the parts without a panel).
//! Rust-only, no C# counterpart. Fake edit source, renderer, exporter and settings store; the save delay is a job the
//! test runs by hand.

use crate::support;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::coordinators::export::{ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::input::review_command::ReviewCommand;
use pr_app::menus::edit::EditAction;
use pr_app::viewmodels::edit::EditParam;
use pr_app::viewmodels::main::WorkspaceStore;
use pr_core::edit::recipe::{CropRecipe, EditRecipe, Vignette};
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::ToneRecipe;
use pr_imaging::develop::render::LookError;
use pr_imaging::pixels::PixelBuffer;
use support::main_env::MainEnv;
use support::preview_fakes::{Gate, lock};

/// Width of a test thumbnail; no photo is this small.
const THUMBNAIL: i32 = 4;
const NAMES: [&str; 3] = ["a.jpg", "b.jpg", "c.jpg"];
const DELAY: &str = "PhotoReviewRs.EditDelay";
const OPEN: &str = "PhotoReviewRs.EditOpen";
const SAVE: &str = "PhotoReviewRs.EditSave";

/// What the fake renderer was asked for.
#[derive(Debug, Clone)]
struct Render {
    thumbnail: bool,
    look: EditLook,
    scale: RenderScale,
}

/// The edits in memory, by file name.
#[derive(Default)]
struct FakeStore {
    recipes: Mutex<HashMap<String, EditRecipe>>,
    saves: Mutex<Vec<(String, EditRecipe)>>,
    render_gate: Arc<Mutex<Option<Arc<Gate>>>>,
    renders: Arc<Mutex<Vec<Render>>>,
    /// File names whose edits cannot be read.
    unreadable: Mutex<Vec<String>>,
}

impl FakeStore {
    /// File name and exposure of every save, in order.
    fn saves(&self) -> Vec<(String, i32)> {
        lock(&self.saves)
            .iter()
            .map(|(name, recipe)| (name.clone(), recipe.exposure))
            .collect()
    }
}

impl EditSource for FakeStore {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        if lock(&self.unreadable).contains(&MainEnv::leaf(photo)) {
            return Err("unreadable".to_owned());
        }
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
        let name = MainEnv::leaf(photo);
        lock(&self.saves).push((name.clone(), handle.recipe.clone()));
        lock(&self.recipes).insert(name, handle.recipe.clone());
        Ok(())
    }
}

struct NoWorkspaceFile;

impl WorkspaceStore for NoWorkspaceFile {
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct FakeExporter {
    requests: Mutex<Vec<ExportRequest>>,
}

impl JpegExporter for FakeExporter {
    fn export(
        &self,
        request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        lock(&self.requests).push(request.clone());
        Ok(Exported {
            path: PathBuf::from("Export").join("a.jpg"),
            width: 10,
            height: 10,
            bytes: 1,
            preview_only: false,
        })
    }
}

/// Three photos in the workspace layout, opened on the first, with `recipes` stored.
fn album(recipes: &[(&str, EditRecipe)]) -> (MainEnv, Arc<FakeStore>) {
    let mut env = MainEnv::new();
    let store = Arc::new(FakeStore::default());
    for (name, recipe) in recipes {
        lock(&store.recipes).insert((*name).to_owned(), recipe.clone());
    }
    let gate = Arc::clone(&store.render_gate);
    let renders = Arc::clone(&store.renders);
    let renderer: ToneRenderer = Arc::new(
        move |base: &PlatformImage, look: &EditLook, scale: RenderScale, _: &CancelToken| {
            lock(&renders).push(Render {
                thumbnail: base.as_pixels().is_some_and(|pixels| pixels.width() == THUMBNAIL),
                look: look.clone(),
                scale,
            });
            let held = lock(&gate).clone();
            if let Some(held) = held {
                assert!(held.wait(), "the render gate was never opened");
            }
            // An edited thumbnail has pixels.
            if let Some(small) = base.as_pixels().filter(|pixels| pixels.width() == THUMBNAIL) {
                let drawn = PixelBuffer::allocate(small.width(), small.height(), small.layout())?;
                return Ok(Some(PlatformImage::Pixels(Arc::new(drawn))));
            }
            Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
        },
    );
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
    let (folder, _) = env.images("album", &NAMES);
    env.open(&folder);
    (env, store)
}

fn settle(env: &mut MainEnv) {
    env.settle();
    env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
}

/// Develop open on the first photo with its recipe read; nothing else is pending.
fn editing_with(recipes: &[(&str, EditRecipe)]) -> (MainEnv, Arc<FakeStore>) {
    let (mut env, store) = album(recipes);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert!(env.vm.edit_recipe().is_some());
    (env, store)
}

fn editing() -> (MainEnv, Arc<FakeStore>) {
    editing_with(&[])
}

/// What a panel captures when a drag begins.
fn target(env: &MainEnv) -> (String, i64) {
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    (photo, env.vm.workspace_revisions().folder)
}

fn drag(env: &mut MainEnv, value: i32) {
    let (photo, epoch) = target(env);
    env.vm.edit_drag(&photo, epoch, EditParam::Exposure, value);
}

fn exposure(env: &MainEnv) -> Option<i32> {
    env.vm.edit_recipe().map(|recipe| recipe.exposure)
}

/// The tone of the rendered image on screen; `None` for the unedited one.
fn shown_tone(env: &MainEnv) -> Option<ToneRecipe> {
    match env.vm.current_image()? {
        PlatformImage::Opaque(any) => any.downcast_ref::<ToneRecipe>().copied(),
        PlatformImage::Pixels(_) => None,
    }
}

fn shown_exposure(env: &MainEnv) -> Option<i32> {
    shown_tone(env).map(|tone| tone.exposure)
}

fn shown_size(env: &MainEnv) -> (i32, i32) {
    let presenter = env.vm.presenter();
    (presenter.current_original_width(), presenter.current_original_height())
}

fn saved(name: &str, exposure: i32) -> (String, i32) {
    (name.to_owned(), exposure)
}

fn toned(exposure: i32) -> EditRecipe {
    EditRecipe {
        exposure,
        ..EditRecipe::default()
    }
}

fn square_crop() -> CropRecipe {
    CropRecipe {
        ratio_width: 1,
        ratio_height: 1,
        ..CropRecipe::default()
    }
}

fn cropped(exposure: i32) -> EditRecipe {
    EditRecipe {
        crop: Some(square_crop()),
        ..toned(exposure)
    }
}

#[test]
fn a_hundred_drag_moves_start_one_save_job() {
    let (mut env, store) = editing();

    for value in 1..=100 {
        drag(&mut env, value);
    }

    assert_eq!(exposure(&env), Some(100));
    assert_eq!(env.runner.count_of(DELAY), 0);
    assert_eq!(env.runner.count_of(SAVE), 0);
    env.vm.edit_drag_end();
    assert_eq!(env.runner.count_of(DELAY), 1);
    settle(&mut env);
    assert_eq!(store.saves(), [saved("a.jpg", 100)]);
    assert_eq!(shown_exposure(&env), Some(100));
}

#[test]
fn a_drag_is_one_history_step() {
    let (mut env, _) = editing();
    for value in [10, 20, 30] {
        drag(&mut env, value);
    }
    env.vm.edit_drag_end();

    env.vm.edit_undo();
    assert_eq!(exposure(&env), Some(0));
    env.vm.edit_undo();

    assert_eq!(env.vm.status_text(), "Nothing left to undo");
}

#[test]
fn a_drag_cancels_the_running_save_delay() {
    let (mut env, store) = editing();
    env.vm.edit_adjust(1, false);
    assert_eq!(env.runner.count_of(DELAY), 1);

    drag(&mut env, 30);
    assert!(env.runner.run_tagged(DELAY), "the delay of the key press");
    env.pump();

    assert_eq!(env.runner.count_of(SAVE), 0);
    env.vm.edit_drag_end();
    settle(&mut env);
    assert_eq!(store.saves(), [saved("a.jpg", 30)]);
}

#[test]
fn a_drag_back_to_its_start_adds_no_step_and_still_saves_the_earlier_change() {
    let (mut env, store) = editing();
    env.vm.edit_adjust(1, false);

    drag(&mut env, 50);
    drag(&mut env, 10);
    env.vm.edit_drag_end();
    settle(&mut env);

    assert_eq!(store.saves(), [saved("a.jpg", 10)]);
    env.vm.edit_undo();
    assert_eq!(exposure(&env), Some(0), "only the key press was a step");
}

#[test]
fn another_slider_or_a_key_in_mid_drag_ends_the_step() {
    let (mut env, _) = editing();
    let (photo, epoch) = target(&env);

    env.vm.edit_drag(&photo, epoch, EditParam::Exposure, 40);
    env.vm.edit_drag(&photo, epoch, EditParam::Contrast, 20);
    assert_eq!(env.vm.edit_param(), Some(EditParam::Contrast));
    env.vm.edit_adjust(1, false);

    env.vm.edit_undo();
    assert_eq!(env.vm.edit_recipe().map(|r| (r.exposure, r.contrast)), Some((40, 20)));
    env.vm.edit_undo();
    assert_eq!(env.vm.edit_recipe().map(|r| (r.exposure, r.contrast)), Some((40, 0)));
    env.vm.edit_undo();
    assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));
}

#[test]
fn navigating_in_mid_drag_saves_the_last_value_to_the_dragged_photo() {
    let (mut env, store) = editing();
    let (first, epoch) = target(&env);
    drag(&mut env, 25);
    drag(&mut env, 35);

    env.vm.next();
    settle(&mut env);
    assert_eq!(store.saves(), [saved("a.jpg", 35)]);

    assert!(env.vm.edit_drag(&first, epoch, EditParam::Exposure, 90).is_empty());
    env.vm.edit_drag_end();
    settle(&mut env);
    assert_eq!(exposure(&env), Some(0), "the next photo");
    assert_eq!(store.saves(), [saved("a.jpg", 35)]);

    env.vm.previous();
    settle(&mut env);
    env.vm.edit_undo();
    assert_eq!(exposure(&env), Some(0), "the cut drag is one step of its photo");
}

#[test]
fn closing_in_mid_drag_saves_the_last_value() {
    let (mut env, store) = editing();
    drag(&mut env, 45);

    assert!(env.vm.defer_close_for_file_action());
    env.vm.show_close_deferred_status();
    assert_eq!(env.runner.count_of(SAVE), 1, "saved without the delay");
    settle(&mut env);

    assert_eq!(store.saves(), [saved("a.jpg", 45)]);
    assert!(!env.vm.defer_close_for_file_action());
}

#[test]
fn another_folder_in_mid_drag_saves_the_last_value() {
    let (mut env, store) = editing();
    drag(&mut env, 15);
    let (other, _) = env.images("other", &["x.jpg"]);

    env.open(&other);
    settle(&mut env);

    assert_eq!(store.saves(), [saved("a.jpg", 15)]);
}

#[test]
fn a_second_drag_end_does_nothing() {
    let (mut env, store) = editing();
    drag(&mut env, 20);

    env.vm.edit_drag_end();
    env.vm.edit_drag_end();

    assert_eq!(env.runner.count_of(DELAY), 1);
    settle(&mut env);
    assert_eq!(store.saves(), [saved("a.jpg", 20)]);
}

#[test]
fn a_drag_while_the_recipe_is_read_is_ignored() {
    let (mut env, store) = album(&[]);
    env.vm.toggle_edit_mode();
    assert_eq!(env.runner.count_of(OPEN), 1);

    drag(&mut env, 50);
    env.vm.edit_drag_end();

    assert_eq!(env.vm.edit_recipe(), None);
    assert_eq!(env.runner.count_of(DELAY), 0);
    settle(&mut env);
    assert_eq!(exposure(&env), Some(0));
    assert!(store.saves().is_empty());
}

#[test]
fn a_command_for_another_photo_or_folder_load_is_refused() {
    let (mut env, store) = editing_with(&[("a.jpg", toned(10))]);
    let (photo, epoch) = target(&env);
    let other = photo.replace("a.jpg", "b.jpg");

    for (photo, epoch) in [(other.as_str(), epoch), (photo.as_str(), epoch - 1)] {
        env.vm.edit_drag(photo, epoch, EditParam::Exposure, 50);
        env.vm.edit_set(photo, epoch, EditParam::Exposure, 50);
        env.vm.edit_clear(photo, epoch, EditParam::Exposure);
        env.vm.edit_reset_all(photo, epoch);
    }
    env.vm.edit_drag_end();
    settle(&mut env);

    assert_eq!(exposure(&env), Some(10));
    assert!(store.saves().is_empty());
}

#[test]
fn set_clear_and_reset_all_stay_in_range_and_are_one_step_each() {
    let (mut env, _) = editing_with(&[("a.jpg", cropped(0))]);
    let (photo, epoch) = target(&env);

    env.vm.edit_set(&photo, epoch, EditParam::Exposure, 9999);
    assert_eq!(exposure(&env), Some(200));
    env.vm.edit_set(&photo, epoch, EditParam::CropRatio, -1);
    assert_eq!(env.vm.edit_recipe().and_then(|r| r.crop), Some(square_crop()));
    env.vm.edit_clear(&photo, epoch, EditParam::Exposure);
    assert_eq!(exposure(&env), Some(0));
    env.vm.edit_set(&photo, epoch, EditParam::Tint, 5);
    env.vm.edit_reset_all(&photo, epoch);
    assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));

    env.vm.edit_undo();
    assert_eq!(
        env.vm.edit_recipe().map(|r| (r.tint, r.crop.is_some())),
        Some((5, true))
    );
    env.vm.edit_undo();
    env.vm.edit_undo();
    assert_eq!(exposure(&env), Some(200));
    env.vm.edit_undo();
    assert_eq!(env.vm.edit_recipe(), Some(cropped(0)));
}

#[test]
fn set_to_ignores_a_custom_crop_ratio() {
    let recipe = cropped(0);

    assert_eq!(EditParam::CropRatio.set_to(recipe.clone(), -1), recipe);
    assert_eq!(EditParam::Exposure.set_to(recipe, -9999).exposure, -200);
}

#[test]
fn paste_after_a_drag_keeps_the_crop() {
    let (mut env, _) = editing_with(&[("a.jpg", cropped(0)), ("b.jpg", toned(30))]);
    env.vm.next();
    settle(&mut env);
    let (second, epoch) = target(&env);
    env.vm.apply_edit_action(&second, epoch, &EditAction::Copy);
    env.vm.previous();
    settle(&mut env);
    let (first, epoch) = target(&env);
    drag(&mut env, 70);

    env.vm.apply_edit_action(&first, epoch, &EditAction::Paste);

    assert_eq!(env.vm.edit_recipe(), Some(cropped(30)));
    env.vm.edit_undo();
    assert_eq!(env.vm.edit_recipe(), Some(cropped(70)), "the drag is its own step");
}

#[test]
fn the_before_command_shows_the_unedited_photo_and_back() {
    let (mut env, store) = editing_with(&[("a.jpg", toned(40))]);
    assert_eq!(shown_exposure(&env), Some(40));

    env.vm.apply_workspace_command(ReviewCommand::TOGGLE_BEFORE_AFTER);
    assert!(env.vm.is_before_shown());
    assert_eq!(shown_tone(&env), None);
    assert!(env.vm.current_image().is_some());
    assert_eq!(env.vm.status_text(), "Before: the unedited photo");
    assert_eq!(exposure(&env), Some(40), "the recipe stays");

    env.vm.apply_workspace_command(ReviewCommand::TOGGLE_BEFORE_AFTER);
    settle(&mut env);
    assert!(!env.vm.is_before_shown());
    assert_eq!(shown_exposure(&env), Some(40));
    assert_eq!(env.vm.status_text(), "Edit: Exposure +0.40");
    assert!(store.saves().is_empty());

    env.format.use_language(true);
    env.vm.toggle_before_after();
    assert_eq!(env.vm.status_text(), "Trước khi sửa: ảnh gốc");
}

#[test]
fn a_command_that_changes_nothing_during_before_keeps_the_before_line() {
    const BEFORE: &str = "Before: the unedited photo";
    let (mut env, store) = editing_with(&[("a.jpg", toned(200))]);
    let (photo, epoch) = target(&env);
    env.vm.set_before_after(true);

    env.vm.edit_adjust(1, false);
    assert_eq!(env.vm.status_text(), BEFORE, "a step at the range limit");
    env.vm.edit_drag(&photo, epoch, EditParam::Exposure, 200);
    env.vm.edit_drag_end();
    assert_eq!(env.vm.status_text(), BEFORE, "a drag to the value it has");
    env.vm.edit_undo();
    assert_eq!(env.vm.status_text(), BEFORE, "an undo without a step");

    assert!(env.vm.edit_select(1).metadata, "the panel marks another row");
    assert_eq!(env.vm.status_text(), BEFORE);
    env.vm.edit_reset(false);
    assert_eq!(env.vm.status_text(), BEFORE, "a reset of a neutral parameter");

    assert!(env.vm.is_before_shown());
    assert_eq!(shown_tone(&env), None);
    settle(&mut env);
    assert!(store.saves().is_empty());
}

#[test]
fn before_shows_the_uncropped_size() {
    let (mut env, _) = editing_with(&[("a.jpg", cropped(0))]);
    let (width, height) = shown_size(&env);
    assert_eq!(width, height, "the square crop");

    env.vm.set_before_after(true);
    let full = shown_size(&env);
    assert_ne!(full.0, full.1);

    env.vm.set_before_after(false);
    settle(&mut env);
    assert_eq!(shown_size(&env), (width, height));
}

#[test]
fn a_change_or_an_undo_during_before_turns_it_off() {
    let (mut env, _) = editing();
    env.vm.edit_adjust(1, false);
    settle(&mut env);

    env.vm.set_before_after(true);
    env.vm.edit_adjust(1, false);
    settle(&mut env);
    assert!(!env.vm.is_before_shown());
    assert_eq!(shown_exposure(&env), Some(20));

    env.vm.set_before_after(true);
    env.vm.edit_undo();
    settle(&mut env);
    assert!(!env.vm.is_before_shown());
    assert_eq!(shown_exposure(&env), Some(10));

    env.vm.set_before_after(true);
    drag(&mut env, 60);
    env.vm.edit_drag_end();
    settle(&mut env);
    assert!(!env.vm.is_before_shown());
    assert_eq!(shown_exposure(&env), Some(60));
}

#[test]
fn another_photo_ends_before_and_the_photo_keeps_its_edit() {
    let (mut env, _) = editing_with(&[("a.jpg", toned(40))]);
    env.vm.set_before_after(true);

    env.vm.next();
    settle(&mut env);
    assert!(!env.vm.is_before_shown());
    assert_eq!(shown_tone(&env), None, "the next photo has no edit");

    env.vm.previous();
    settle(&mut env);
    assert!(!env.vm.is_before_shown());
    assert_eq!(shown_exposure(&env), Some(40));
}

#[test]
fn leaving_develop_or_the_workspace_ends_before() {
    let (mut env, _) = editing_with(&[("a.jpg", toned(40))]);
    env.vm.set_before_after(true);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert!(!env.vm.is_before_shown());
    assert_eq!(shown_exposure(&env), Some(40));

    env.vm.toggle_edit_mode();
    settle(&mut env);
    env.vm.set_before_after(true);
    env.vm.switch_layout();
    settle(&mut env);
    assert!(env.vm.is_edit_mode());
    assert!(!env.vm.is_before_shown());
    assert_eq!(shown_exposure(&env), Some(40));
}

#[test]
fn before_is_refused_outside_develop_and_while_the_recipe_is_read() {
    let (mut env, _) = album(&[]);
    assert!(env.vm.set_before_after(true).is_empty());
    assert!(!env.vm.is_before_shown());

    env.vm.toggle_edit_mode();
    assert!(env.vm.set_before_after(true).is_empty());
    assert!(!env.vm.is_before_shown());
}

#[test]
fn an_export_during_before_still_contains_the_edit() {
    let (mut env, _) = editing();
    let exporter = Arc::new(FakeExporter::default());
    env.vm.set_exporter(exporter.clone());
    env.vm.edit_adjust(1, false);
    env.vm.set_before_after(true);

    env.vm.export_current();
    env.settle_holding("the export of the unsaved edit", &[DELAY], |env| !env.vm.is_exporting());
    settle(&mut env);
    assert!(env.vm.is_before_shown());
    env.vm.export_current();
    settle(&mut env);

    let edits: Vec<EditLook> = lock(&exporter.requests)
        .iter()
        .map(|request| request.edit.clone())
        .collect();
    assert_eq!(edits, [EditLook::of(&toned(10)), EditLook::of(&toned(10))]);
}

#[test]
fn a_render_that_ends_during_before_does_not_bring_the_edit_back() {
    let (mut env, store) = editing();
    let gate = Gate::new();
    *lock(&store.render_gate) = Some(Arc::clone(&gate));
    env.vm.edit_adjust(1, false);

    env.vm.set_before_after(true);
    gate.open();
    settle(&mut env);

    assert_eq!(store.saves(), [saved("a.jpg", 10)], "the save went on");
    assert!(env.vm.is_before_shown());
    assert_eq!(shown_tone(&env), None);
    env.vm.set_before_after(false);
    settle(&mut env);
    assert_eq!(shown_exposure(&env), Some(10));
}

#[test]
fn a_value_passed_in_mid_drag_does_not_take_the_crop_offset_with_it() {
    // Full size in the photo's own ratio is no crop: the offset is dropped there.
    let sized = CropRecipe {
        size: 500,
        offset_x: 400,
        ..CropRecipe::default()
    };
    let shaped = CropRecipe {
        offset_x: 400,
        ..square_crop()
    };
    for (crop, param, through, back) in [
        (sized, EditParam::CropSize, 1000, 500),
        (shaped, EditParam::CropRatio, 0, 1),
    ] {
        let recipe = EditRecipe {
            crop: Some(crop),
            ..EditRecipe::default()
        };
        let (mut env, _) = editing_with(&[("a.jpg", recipe.clone())]);
        let (photo, epoch) = target(&env);

        env.vm.edit_drag(&photo, epoch, param, through);
        assert_eq!(env.vm.edit_recipe().and_then(|r| r.crop), None, "{param:?}");
        env.vm.edit_drag(&photo, epoch, param, back);
        env.vm.edit_drag_end();

        assert_eq!(env.vm.edit_recipe(), Some(recipe), "{param:?}");
    }
}

/// The panel half: what the Develop panel shows and what the pointer does to it.
mod panel {
    use super::*;

    use pr_app::input::primitives::{PointD, RectD};
    use pr_app::workspace::builder::PanelBuilder;
    use pr_app::workspace::interact::Outcome;
    use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot, develop, edit_rows};
    use pr_app::workspace::scene::{ItemKind, SLIDER_KNOB_WIDTH, SceneItem};

    const RESET: u32 = 128;
    const BEFORE: u32 = 129;
    const EXPOSURE: u32 = 0;
    const HIGHLIGHTS: u32 = 4;

    /// The code of the slider of `param`: its place in `EditParam::ALL`.
    fn code_of(param: EditParam) -> u32 {
        (0..)
            .zip(EditParam::ALL)
            .find_map(|(code, other)| (other == param).then_some(code))
            .expect("a parameter")
    }

    fn snapshot(env: &MainEnv) -> PanelSnapshot {
        panels::read(PanelKind::Develop, &env.vm, &ShellSnapshot::default())
    }

    fn develop_snapshot(env: &MainEnv) -> develop::Snapshot {
        match snapshot(env) {
            PanelSnapshot::Develop(snapshot) => snapshot,
            other => panic!("not the develop panel: {other:?}"),
        }
    }

    fn items(snapshot: &PanelSnapshot, language: &str) -> Vec<SceneItem> {
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 250.0,
            height: 600.0,
        };
        let mut builder = PanelBuilder::new(PanelKind::Develop.owner(), area, language);
        panels::build(snapshot, &mut builder);
        builder.finish(false).items
    }

    fn geometry(env: &MainEnv) -> PanelSnapshot {
        panels::read(PanelKind::Geometry, &env.vm, &ShellSnapshot::default())
    }

    fn geometry_items(snapshot: &PanelSnapshot, language: &str) -> Vec<SceneItem> {
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 250.0,
            height: 600.0,
        };
        let mut builder = PanelBuilder::new(PanelKind::Geometry.owner(), area, language);
        panels::build(snapshot, &mut builder);
        builder.finish(false).items
    }

    fn geometry_item(snapshot: &PanelSnapshot, code: u32) -> SceneItem {
        geometry_items(snapshot, "en")
            .into_iter()
            .find(|item| item.id.index & 0xFF == code)
            .expect("item")
    }

    #[test]
    fn the_geometry_panel_has_the_crop_rows_the_crop_button_and_both_turns() {
        let (mut env, _) = editing();
        for (language, crop, left, right) in [
            ("en", "Crop", "Rotate left", "Rotate right"),
            ("vi", "Cắt ảnh", "Xoay trái", "Xoay phải"),
        ] {
            let items = geometry_items(&geometry(&env), language);
            let sliders = items
                .iter()
                .filter_map(|item| match item.kind {
                    ItemKind::Slider { value, min, max } => Some((value, min, max)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(
                sliders,
                [
                    (0.0, 0.0, 9.0),
                    (1000.0, 1.0, 1000.0),
                    (0.0, -1000.0, 1000.0),
                    (0.0, -1000.0, 1000.0),
                    (0.0, -1500.0, 1500.0),
                ]
            );
            let buttons: Vec<&str> = items
                .iter()
                .filter_map(|item| match &item.kind {
                    ItemKind::Button { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(buttons, [crop, left, right]);
        }
        for (code, turns) in [(134, 1), (133, 0), (133, 3)] {
            let shown = geometry(&env);
            let button = geometry_item(&shown, code);
            assert!(send(&mut env, &shown, click(&button, 0.5), Some(button.rect)));
            assert_eq!(env.vm.edit_recipe().map(|recipe| recipe.geometry.turns), Some(turns));
        }
    }

    #[test]
    fn a_drag_stays_open_when_the_chosen_value_moves_to_another_panel() {
        let (mut env, _) = editing();
        drag(&mut env, 40);
        for _ in 0..4 {
            env.vm.edit_select_group(1);
        }
        assert_eq!(env.vm.edit_param(), Some(EditParam::CurveLow));

        env.vm.want_panels(&[PanelKind::Develop]);
        assert_eq!(env.runner.count_of(DELAY), 0, "the slider that is held is on screen");
        env.vm.want_panels(&[PanelKind::Curve]);
        assert_eq!(env.runner.count_of(DELAY), 1);
    }

    /// The item with this code (the low byte of its id), the header apart.
    fn item(snapshot: &PanelSnapshot, code: u32) -> SceneItem {
        items(snapshot, "en")
            .into_iter()
            .find(|item| item.id.index & 0xFF == code)
            .expect("item")
    }

    /// A point of the slider where its knob stands for `share` of the range.
    fn at(item: &SceneItem, share: f64) -> PointD {
        PointD {
            x: item.rect.x + SLIDER_KNOB_WIDTH / 2.0 + share * (item.rect.width - SLIDER_KNOB_WIDTH),
            y: item.rect.y + 1.0,
        }
    }

    fn click(item: &SceneItem, share: f64) -> Outcome {
        Outcome::Click {
            id: item.id,
            at: at(item, share),
            ctrl: false,
            shift: false,
        }
    }

    fn moved(item: &SceneItem, share: f64) -> Outcome {
        Outcome::Drag {
            id: item.id,
            from: at(item, 0.5),
            at: at(item, share),
        }
    }

    /// Runs what `outcome` on the scene of `snapshot` means; false when it means nothing.
    fn send(env: &mut MainEnv, snapshot: &PanelSnapshot, outcome: Outcome, rect: Option<RectD>) -> bool {
        let Some(action) = panels::action(&outcome, rect, snapshot) else {
            return false;
        };
        panels::apply(&mut env.vm, &action);
        true
    }

    #[test]
    fn the_panel_has_a_slider_and_a_value_text_per_param_and_three_buttons() {
        let (env, _) = editing_with(&[("a.jpg", toned(40))]);
        let shown = develop_snapshot(&env);
        for (language, reset, before, pick) in [
            ("en", "Reset all", "Before / After", "Pick neutral point"),
            ("vi", "Đặt lại tất cả", "Trước / Sau", "Chọn điểm xám"),
        ] {
            let items = items(&snapshot(&env), language);
            let sliders: Vec<(f64, f64, f64)> = items
                .iter()
                .filter_map(|item| match item.kind {
                    ItemKind::Slider { value, min, max } => Some((value, min, max)),
                    _ => None,
                })
                .collect();
            assert_eq!(sliders.len(), edit_rows::params_of(PanelKind::Develop).count());
            assert_eq!(sliders[0], (40.0, -200.0, 200.0));
            assert_eq!(sliders[4], (0.0, -100.0, 100.0));
            let texts: Vec<&str> = items
                .iter()
                .filter_map(|item| match &item.kind {
                    ItemKind::Label { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(texts, shown.rows);
            let buttons: Vec<&str> = items
                .iter()
                .filter_map(|item| match &item.kind {
                    ItemKind::Button { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(buttons, [reset, before, pick]);
        }
    }

    #[test]
    fn the_offset_sliders_are_disabled_without_a_crop() {
        let (env, _) = editing();
        let enabled = |env: &MainEnv| {
            [EditParam::CropX, EditParam::CropY].map(|param| geometry_item(&geometry(env), code_of(param)).enabled)
        };
        assert_eq!(enabled(&env), [false, false]);

        let (env, _) = editing_with(&[("a.jpg", cropped(0))]);
        assert_eq!(enabled(&env), [true, true]);
    }

    #[test]
    fn a_slider_position_maps_to_the_value_at_both_ends_and_between() {
        let (env, _) = editing_with(&[("a.jpg", cropped(0))]);
        let shown = snapshot(&env);
        let own = (0..)
            .zip(EditParam::ALL)
            .filter(|&(_, param)| edit_rows::panel_of(param) == PanelKind::Develop);
        for (code, param) in own {
            let slider = item(&shown, code);
            let (min, max) = param.range();
            let quarter = (f64::from(min) + (f64::from(max - min) * 0.25).round()) as i32;
            for (share, expected) in [(-1.0, min), (0.0, min), (0.25, quarter), (1.0, max), (2.0, max)] {
                let action = panels::action(&click(&slider, share), Some(slider.rect), &shown);
                let Some(panels::PanelAction::Develop(action)) = action else {
                    panic!("no action for {param:?}");
                };
                assert_eq!(action.command, develop::Command::Set(param, expected), "{share}");
            }
            let narrow = RectD {
                width: SLIDER_KNOB_WIDTH,
                ..slider.rect
            };
            assert!(panels::action(&click(&slider, 0.5), Some(narrow), &shown).is_none());
        }
    }

    #[test]
    fn a_click_on_a_slider_sets_it_as_one_step() {
        let (mut env, _) = editing();
        let shown = snapshot(&env);
        let slider = item(&shown, EXPOSURE);

        assert!(send(&mut env, &shown, click(&slider, 1.0), Some(slider.rect)));

        assert_eq!(exposure(&env), Some(200));
        env.vm.edit_undo();
        assert_eq!(exposure(&env), Some(0));
    }

    #[test]
    fn a_double_click_resets_only_that_value() {
        let recipe = EditRecipe {
            contrast: 20,
            ..toned(40)
        };
        let (mut env, _) = editing_with(&[("a.jpg", recipe)]);
        let shown = snapshot(&env);
        let slider = item(&shown, EXPOSURE);

        assert!(send(
            &mut env,
            &shown,
            Outcome::DoubleClick(slider.id),
            Some(slider.rect)
        ));

        assert_eq!(env.vm.edit_recipe().map(|r| (r.exposure, r.contrast)), Some((0, 20)));
    }

    #[test]
    fn the_reset_button_clears_every_value_and_the_crop_as_one_step() {
        let (mut env, _) = editing_with(&[("a.jpg", cropped(40))]);
        let shown = snapshot(&env);
        let button = item(&shown, RESET);

        assert!(send(&mut env, &shown, click(&button, 0.5), Some(button.rect)));

        assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));
        env.vm.edit_undo();
        assert_eq!(env.vm.edit_recipe(), Some(cropped(40)));
    }

    #[test]
    fn the_before_button_shows_the_unedited_photo_and_is_marked_active() {
        let (mut env, _) = editing_with(&[("a.jpg", toned(40))]);
        let shown = snapshot(&env);
        let button = item(&shown, BEFORE);

        assert!(send(&mut env, &shown, click(&button, 0.5), Some(button.rect)));

        assert!(env.vm.is_before_shown());
        let kind = item(&snapshot(&env), BEFORE).kind;
        assert!(matches!(kind, ItemKind::Button { active: true, .. }), "{kind:?}");
    }

    #[test]
    fn a_panel_drag_ends_on_release_with_the_release_position() {
        let (mut env, store) = editing();
        let shown = snapshot(&env);
        let slider = item(&shown, EXPOSURE);

        send(&mut env, &shown, moved(&slider, 0.75), Some(slider.rect));
        assert_eq!(exposure(&env), Some(100));
        assert_eq!(env.runner.count_of(DELAY), 0);
        let release = Outcome::DragEnd {
            id: slider.id,
            at: at(&slider, 1.0),
        };
        send(&mut env, &shown, release, Some(slider.rect));

        assert_eq!(env.runner.count_of(DELAY), 1);
        settle(&mut env);
        assert_eq!(store.saves(), [saved("a.jpg", 200)]);
    }

    #[test]
    fn a_lost_capture_ends_the_drag_and_keeps_the_last_value() {
        let (mut env, store) = editing();
        let shown = snapshot(&env);
        let slider = item(&shown, EXPOSURE);
        send(&mut env, &shown, moved(&slider, 0.75), Some(slider.rect));

        send(&mut env, &shown, Outcome::DragCancel(slider.id), None);

        assert_eq!(env.runner.count_of(DELAY), 1);
        settle(&mut env);
        assert_eq!(store.saves(), [saved("a.jpg", 100)]);
    }

    #[test]
    fn escape_during_a_drag_restores_the_value_without_a_history_step() {
        let (mut env, store) = editing();
        env.vm.edit_adjust(1, false);
        drag(&mut env, 90);

        assert!(env.vm.edit_drag_cancel().is_some());

        assert_eq!(exposure(&env), Some(10));
        settle(&mut env);
        assert_eq!(store.saves(), [saved("a.jpg", 10)]);
        env.vm.edit_undo();
        assert_eq!(exposure(&env), Some(0), "only the key press was a step");
    }

    #[test]
    fn moves_after_a_cancelled_drag_are_ignored_with_the_old_and_the_new_scene() {
        let (mut env, _) = editing();
        let old = snapshot(&env);
        let slider = item(&old, EXPOSURE);
        send(&mut env, &old, moved(&slider, 0.75), Some(slider.rect));
        env.vm.edit_drag_cancel();

        send(&mut env, &old, moved(&slider, 1.0), Some(slider.rect));
        assert_eq!(exposure(&env), Some(0), "the old scene is refused");
        let new = snapshot(&env);
        assert!(!send(&mut env, &new, moved(&slider, 1.0), Some(slider.rect)));
        assert_eq!(exposure(&env), Some(0));
    }

    #[test]
    fn a_drag_cancel_without_a_drag_is_none() {
        let (mut env, _) = editing();
        assert!(env.vm.edit_drag_cancel().is_none());

        drag(&mut env, 30);
        env.vm.edit_drag_end();
        assert!(env.vm.edit_drag_cancel().is_none());
        assert_eq!(exposure(&env), Some(30));
    }

    #[test]
    fn a_press_from_the_previous_photo_changes_nothing() {
        let (mut env, store) = editing();
        let old = snapshot(&env);
        let slider = item(&old, EXPOSURE);
        send(&mut env, &old, moved(&slider, 0.75), Some(slider.rect));

        env.vm.next();
        settle(&mut env);

        let new = snapshot(&env);
        assert!(!send(&mut env, &new, moved(&slider, 1.0), Some(slider.rect)));
        send(&mut env, &old, moved(&slider, 1.0), Some(slider.rect));
        assert_eq!(exposure(&env), Some(0));
        assert_eq!(store.saves(), [saved("a.jpg", 100)]);
    }

    #[test]
    fn an_action_of_an_old_folder_load_is_refused() {
        let (mut env, _) = editing();
        let mut shown = develop_snapshot(&env);
        if let Some(target) = shown.target.as_mut() {
            target.folder_epoch -= 1;
        }
        let shown = PanelSnapshot::Develop(shown);
        let slider = item(&shown, EXPOSURE);

        send(&mut env, &shown, click(&slider, 1.0), Some(slider.rect));

        assert_eq!(exposure(&env), Some(0));
    }

    #[test]
    fn a_pixel_next_to_the_middle_means_the_neutral_value() {
        let (env, _) = editing_with(&[("a.jpg", cropped(0))]);
        let shown = snapshot(&env);
        // At 150 % the two physical pixels next to the middle of the panel's slider are a third of a DIP off it.
        let crop_shown = geometry(&env);
        for param in [EditParam::Exposure, EditParam::CropX, EditParam::CropY] {
            let code = code_of(param);
            let in_develop = param == EditParam::Exposure;
            let shown = if in_develop { &shown } else { &crop_shown };
            let slider = if in_develop {
                item(shown, code)
            } else {
                geometry_item(shown, code)
            };
            let command = |action: Option<panels::PanelAction>| match action {
                Some(panels::PanelAction::Develop(action) | panels::PanelAction::Geometry(action)) => action.command,
                other => panic!("no action for {param:?}: {other:?}"),
            };
            let span = slider.rect.width - SLIDER_KNOB_WIDTH;
            for offset in [-1.0 / 3.0, 0.0, 1.0 / 3.0] {
                let action = panels::action(&click(&slider, 0.5 + offset / span), Some(slider.rect), shown);
                assert_eq!(command(action), develop::Command::Set(param, 0), "{offset}");
            }
            for offset in [-1.0, 1.0] {
                let action = command(panels::action(
                    &click(&slider, 0.5 + offset / span),
                    Some(slider.rect),
                    shown,
                ));
                assert!(
                    matches!(action, develop::Command::Set(_, value) if f64::from(value) * offset > 0.0),
                    "{offset}: {action:?}"
                );
            }
        }
    }

    #[test]
    fn undo_in_mid_drag_is_not_undone_by_the_rest_of_the_press() {
        let (mut env, store) = editing();
        let old = snapshot(&env);
        let slider = item(&old, EXPOSURE);
        send(&mut env, &old, moved(&slider, 0.75), Some(slider.rect));

        let changes = env.vm.edit_undo();
        assert!(changes.metadata, "the panel is rebuilt");
        let new = snapshot(&env);
        assert!(!send(&mut env, &new, moved(&slider, 1.0), Some(slider.rect)));
        send(&mut env, &old, moved(&slider, 1.0), Some(slider.rect));
        let release = Outcome::DragEnd {
            id: slider.id,
            at: at(&slider, 0.75),
        };
        send(&mut env, &old, release, Some(slider.rect));
        settle(&mut env);

        assert_eq!(exposure(&env), Some(0));
        assert_eq!(store.saves(), [saved("a.jpg", 0)]);
        env.vm.edit_undo();
        assert_eq!(env.vm.status_text(), "Nothing left to undo");
    }

    #[test]
    fn a_reset_key_in_mid_drag_is_not_overwritten_by_the_release() {
        let (mut env, store) = editing();
        let old = snapshot(&env);
        let slider = item(&old, EXPOSURE);
        send(&mut env, &old, moved(&slider, 0.75), Some(slider.rect));

        env.vm.edit_reset(false);
        let release = Outcome::DragEnd {
            id: slider.id,
            at: at(&slider, 0.75),
        };
        send(&mut env, &old, release, Some(slider.rect));
        settle(&mut env);

        assert_eq!(exposure(&env), Some(0));
        assert_eq!(store.saves(), [saved("a.jpg", 0)]);
        env.vm.edit_undo();
        assert_eq!(exposure(&env), Some(100), "the drag is one step, the key another");
        env.vm.edit_undo();
        assert_eq!(exposure(&env), Some(0));
    }

    #[test]
    fn a_key_that_changes_nothing_still_ends_the_press_and_the_next_one_works() {
        let (mut env, _) = editing();
        let old = snapshot(&env);
        let slider = item(&old, EXPOSURE);
        send(&mut env, &old, moved(&slider, 1.0), Some(slider.rect));

        // Already at the highest value.
        let changes = env.vm.edit_adjust(1, false);
        assert!(changes.metadata, "the panel is rebuilt");
        send(&mut env, &old, moved(&slider, 0.75), Some(slider.rect));
        assert_eq!(exposure(&env), Some(200));

        let new = snapshot(&env);
        let slider = item(&new, EXPOSURE);
        assert!(send(&mut env, &new, moved(&slider, 0.75), Some(slider.rect)));
        assert_eq!(exposure(&env), Some(100));
    }

    #[test]
    fn every_item_of_the_panel_has_its_own_id() {
        let (env, _) = editing_with(&[("a.jpg", cropped(0))]);
        let items = items(&snapshot(&env), "en");

        let ids: std::collections::HashSet<u32> = items.iter().map(|item| item.id.index).collect();

        assert_eq!(ids.len(), items.len());
    }

    #[test]
    fn a_drag_of_a_new_value_is_one_step_and_is_saved() {
        let (mut env, store) = editing();
        let shown = snapshot(&env);
        let slider = item(&shown, HIGHLIGHTS);
        let highlights = |env: &MainEnv| env.vm.edit_recipe().map(|recipe| recipe.develop.highlights);

        send(&mut env, &shown, moved(&slider, 0.25), Some(slider.rect));
        assert_eq!(highlights(&env), Some(-50));
        send(&mut env, &shown, moved(&slider, 0.75), Some(slider.rect));
        let release = Outcome::DragEnd {
            id: slider.id,
            at: at(&slider, 0.75),
        };
        send(&mut env, &shown, release, Some(slider.rect));
        settle(&mut env);

        assert_eq!(highlights(&env), Some(50));
        let stored = lock(&store.recipes).get("a.jpg").cloned().expect("saved");
        assert_eq!(stored.develop.highlights, 50);
        env.vm.edit_undo();
        assert_eq!(highlights(&env), Some(0));
        env.vm.edit_undo();
        assert_eq!(env.vm.status_text(), "Nothing left to undo");
    }

    #[test]
    fn undo_in_mid_drag_keeps_the_step_before_the_drag() {
        let (mut env, _) = editing();
        env.vm.edit_adjust(1, false);
        let (photo, epoch) = target(&env);
        env.vm.edit_drag(&photo, epoch, EditParam::Highlights, 40);
        let values = |env: &MainEnv| {
            env.vm
                .edit_recipe()
                .map(|recipe| (recipe.exposure, recipe.develop.highlights))
        };

        env.vm.edit_undo();
        assert_eq!(values(&env), Some((10, 0)));
        env.vm.edit_undo();
        assert_eq!(values(&env), Some((0, 0)));
    }

    #[test]
    fn an_unsaved_new_value_reaches_the_export() {
        let (mut env, _) = editing();
        let exporter = Arc::new(FakeExporter::default());
        env.vm.set_exporter(exporter.clone());
        let (photo, epoch) = target(&env);
        env.vm.edit_set(&photo, epoch, EditParam::Vibrance, 30);

        env.vm.export_current();
        env.settle_holding("the export of the unsaved edit", &[DELAY], |env| !env.vm.is_exporting());

        let vibrance: Vec<i32> = lock(&exporter.requests)
            .iter()
            .map(|request| request.edit.develop.vibrance)
            .collect();
        assert_eq!(vibrance, [30]);
    }

    #[test]
    fn hiding_the_develop_panel_ends_a_drag() {
        let (mut env, _) = editing();
        drag(&mut env, 40);

        env.vm.want_panels(&[PanelKind::Develop]);
        assert_eq!(env.runner.count_of(DELAY), 0);
        env.vm.want_panels(&[]);

        assert_eq!(env.runner.count_of(DELAY), 1);
    }
}

/// The crop frame (W15): the recipe holds the crop all the time, the screen shows the whole photo.
mod crop_frame {
    use super::*;

    use pr_app::input::primitives::{PointD, RectD};
    use pr_app::input::shortcut_router::WorkspaceKeys;
    use pr_app::workspace::builder::PanelBuilder;
    use pr_app::workspace::crop::CropPart;
    use pr_app::workspace::interact::Outcome;
    use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot, crop};
    use pr_app::workspace::scene::{ItemKind, SceneItem};
    use pr_imaging::develop::render::render_look;
    use pr_imaging::pixels::PixelLayout;

    /// The image area of the tests, and the photo in it.
    const AREA: RectD = RectD {
        x: 200.0,
        y: 50.0,
        width: 700.0,
        height: 500.0,
    };
    const PHOTO: RectD = RectD {
        x: 50.0,
        y: 50.0,
        width: 600.0,
        height: 400.0,
    };

    fn cropping_with(recipes: &[(&str, EditRecipe)]) -> (MainEnv, Arc<FakeStore>) {
        let (mut env, store) = editing_with(recipes);
        env.vm.apply_workspace_command(ReviewCommand::TOGGLE_CROP);
        settle(&mut env);
        assert!(env.vm.is_cropping());
        (env, store)
    }

    fn stored(env: &MainEnv) -> Option<CropRecipe> {
        env.vm.edit_recipe().expect("a recipe").crop
    }

    /// Pulls a part by these shares of the photo, without the release.
    fn pull(env: &mut MainEnv, part: (i8, i8), x: f64, y: f64) {
        let (photo, epoch) = target(env);
        env.vm
            .crop_drag(&photo, epoch, CropPart::at(part.0, part.1), PointD { x, y });
    }

    fn snapshot(env: &MainEnv) -> PanelSnapshot {
        let shell = ShellSnapshot {
            photo: PHOTO,
            ..ShellSnapshot::default()
        };
        panels::read(PanelKind::Crop, &env.vm, &shell)
    }

    fn items(snapshot: &PanelSnapshot) -> Vec<SceneItem> {
        let mut builder = PanelBuilder::new(PanelKind::Crop.owner(), AREA, "en");
        panels::build(snapshot, &mut builder);
        builder.finish(false).items
    }

    #[test]
    fn the_frame_shows_the_whole_photo_and_closing_it_the_crop() {
        let (mut env, store) = editing_with(&[("a.jpg", cropped(40))]);
        let small = shown_size(&env);
        assert_eq!(small.0, small.1, "the square crop");

        env.vm.apply_workspace_command(ReviewCommand::TOGGLE_CROP);
        settle(&mut env);

        assert_eq!(env.vm.workspace_keys(), WorkspaceKeys::Crop);
        let (kept, whole) = env.vm.crop_frame().expect("a frame");
        assert_eq!(shown_size(&env), whole);
        assert_ne!(whole.0, whole.1);
        assert_eq!((kept.width, kept.height), small);
        assert_eq!(shown_exposure(&env), Some(40), "with its tone");
        assert!(!env.vm.is_before_shown());

        env.vm.apply_workspace_command(ReviewCommand::TOGGLE_CROP);
        settle(&mut env);

        assert_eq!(env.vm.workspace_keys(), WorkspaceKeys::Develop);
        assert_eq!(shown_size(&env), small);
        assert!(store.saves().is_empty(), "nothing changed");
    }

    #[test]
    fn an_unedited_photo_can_be_cropped_and_is_not_the_before_photo() {
        let (mut env, _) = cropping_with(&[]);
        assert!(!env.vm.is_before_shown());
        let (kept, whole) = env.vm.crop_frame().expect("a frame");
        assert_eq!((kept.width, kept.height), whole);

        pull(&mut env, (1, 1), -0.5, -0.5);
        env.vm.edit_drag_end();

        let (kept, _) = env.vm.crop_frame().expect("still whole on screen");
        assert!(kept.width < whole.0 && kept.height < whole.1);
        assert_eq!((kept.x, kept.y), (0, 0));
        env.vm.toggle_crop();
        settle(&mut env);
        assert_eq!(shown_size(&env), (kept.width, kept.height));
    }

    #[test]
    fn a_frame_pulled_while_the_window_waits_to_close_is_not_pulled_twice() {
        let (mut env, store) = cropping_with(&[]);
        pull(&mut env, (1, 1), -0.2, -0.2);
        let pulled = stored(&env);
        assert!(pulled.is_some());
        let press = env.vm.edit_gesture();

        assert!(env.vm.defer_close_for_file_action());
        env.vm.show_close_deferred_status();
        assert_ne!(env.vm.edit_gesture(), press, "the panel refuses the rest of the press");
        pull(&mut env, (1, 1), -0.2, -0.2);
        pull(&mut env, (1, 1), -0.25, -0.25);

        assert_eq!(stored(&env), pulled);
        settle(&mut env);
        assert_eq!(store.saves().len(), 1);
    }

    fn turn(env: &mut MainEnv, turns: i32) {
        let (photo, epoch) = target(env);
        env.vm.edit_turn(&photo, epoch, turns);
    }

    fn turns(env: &MainEnv) -> i32 {
        env.vm.edit_recipe().expect("a recipe").geometry.turns
    }

    #[test]
    fn the_frame_is_dragged_as_the_turned_photo_shows_it() {
        // The top left quarter of the screen is this corner of the photo before its turn.
        for (quarter, offsets) in [
            (0, (-1000, -1000)),
            (1, (-1000, 1000)),
            (2, (1000, 1000)),
            (3, (1000, -1000)),
        ] {
            let (mut env, _) = cropping_with(&[]);
            turn(&mut env, quarter);
            settle(&mut env);
            let (kept, whole) = env.vm.crop_frame().expect("a frame");
            let expected = if quarter % 2 == 1 { (4000, 6000) } else { (6000, 4000) };
            assert_eq!(whole, expected, "{quarter}");
            assert_eq!(shown_size(&env), whole);
            assert_eq!((kept.width, kept.height), whole);

            pull(&mut env, (1, 1), -0.5, -0.5);
            env.vm.edit_drag_end();
            settle(&mut env);

            let crop = stored(&env).expect("a crop");
            assert_eq!(
                (crop.size, crop.offset_x, crop.offset_y),
                (500, offsets.0, offsets.1),
                "{quarter}"
            );
            let (kept, _) = env.vm.crop_frame().expect("a frame");
            assert_eq!(
                (kept.x, kept.y, kept.width, kept.height),
                (0, 0, whole.0 / 2, whole.1 / 2),
                "{quarter}"
            );
            env.vm.toggle_crop();
            settle(&mut env);
            assert_eq!(shown_size(&env), (kept.width, kept.height), "{quarter}");
        }
    }

    #[test]
    fn the_frame_stays_as_it_was_until_the_turned_photo_is_shown() {
        let (mut env, _) = cropping_with(&[]);
        let before = env.vm.crop_frame().expect("a frame");

        turn(&mut env, 1);
        assert_eq!(env.vm.crop_frame(), Some(before));
        pull(&mut env, (1, 1), -0.5, -0.5);
        assert_eq!(stored(&env), None, "a frame that lags takes no drag");

        settle(&mut env);
        assert_eq!(env.vm.crop_frame().expect("a frame").1, (4000, 6000));
    }

    #[test]
    fn closing_the_frame_after_a_turn_never_shows_the_upright_photo() {
        for close in [ReviewCommand::TOGGLE_CROP, ReviewCommand::WORKSPACE_ESCAPE] {
            let (mut env, _) = cropping_with(&[("a.jpg", toned(40))]);
            turn(&mut env, 1);
            // Before the save delay, whose end would render the turned look behind the frame.
            env.settle_holding("the turned frame", &[DELAY], |env| {
                shown_size(env) == (4000, 6000) && !env.vm.presenter().is_developing()
            });

            env.vm.apply_workspace_command(close);

            assert!(!env.vm.is_cropping());
            assert_eq!(shown_size(&env), (4000, 6000), "{close:?}");
            assert_eq!(shown_exposure(&env), Some(40), "{close:?}");
            settle(&mut env);
            assert_eq!(shown_size(&env), (4000, 6000), "{close:?}");
        }
    }

    #[test]
    fn the_turn_command_turns_the_photo() {
        let (mut env, _) = editing();

        env.vm.apply_edit_command(ReviewCommand::edit_turn(-1));

        assert_eq!(turns(&env), 3);
    }

    #[test]
    fn escape_after_a_turn_gives_the_old_crop_and_keeps_the_turn() {
        let (mut env, _) = cropping_with(&[("a.jpg", cropped(0))]);
        pull(&mut env, (1, 1), -0.2, -0.2);
        env.vm.edit_drag_end();
        turn(&mut env, 1);
        settle(&mut env);

        env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
        settle(&mut env);

        assert_eq!(stored(&env), Some(square_crop()));
        assert_eq!(turns(&env), 1);
    }

    #[test]
    fn a_turn_swaps_the_sides_on_screen_and_in_the_export_and_before_keeps_it() {
        let (mut env, _) = editing_with(&[("a.jpg", toned(40))]);
        let exporter = Arc::new(FakeExporter::default());
        env.vm.set_exporter(exporter.clone());

        turn(&mut env, -1);
        settle(&mut env);
        assert_eq!(shown_size(&env), (4000, 6000));
        env.vm.export_current();
        settle(&mut env);
        let exported: Vec<i32> = lock(&exporter.requests)
            .iter()
            .map(|request| request.edit.geometry.turns)
            .collect();
        assert_eq!(exported, [3]);

        env.vm.set_before_after(true);
        settle(&mut env);
        assert!(env.vm.is_before_shown());
        assert_eq!(shown_size(&env), (4000, 6000));
        assert_eq!(shown_exposure(&env), Some(0));
        env.vm.set_before_after(false);
        settle(&mut env);
        assert!(!env.vm.is_before_shown());
        assert_eq!(shown_exposure(&env), Some(40));

        let (photo, epoch) = target(&env);
        env.vm.edit_reset_all(&photo, epoch);
        settle(&mut env);
        assert_eq!(turns(&env), 0);
        assert_eq!(shown_size(&env), (6000, 4000));
    }

    #[test]
    fn the_crop_values_are_those_of_the_turned_photo() {
        let mut recipe = EditRecipe {
            crop: Some(CropRecipe {
                ratio_width: 3,
                ratio_height: 2,
                ..CropRecipe::default()
            }),
            ..EditRecipe::default()
        };
        recipe.geometry.turns = 1;
        // 2:3 on screen.
        assert_eq!(EditParam::CropRatio.value(&recipe), 7);

        // Left on screen is the bottom of the photo before its turn.
        let left = EditParam::CropX.set_to(recipe, -1000);
        let crop = left.crop.expect("a crop");
        assert_eq!((crop.offset_x, crop.offset_y), (0, 1000));
        assert_eq!((crop.ratio_width, crop.ratio_height), (3, 2));
        assert_eq!(EditParam::CropX.value(&left), -1000);
        assert_eq!(EditParam::CropY.value(&left), 0);
    }

    #[test]
    fn a_drag_is_one_step_and_one_save() {
        let (mut env, store) = cropping_with(&[("a.jpg", cropped(0))]);
        for share in [-0.1, -0.2, -0.3] {
            pull(&mut env, (1, 1), share, share);
        }
        env.vm.edit_drag_end();
        settle(&mut env);

        let after = stored(&env).expect("a crop");
        assert_eq!((after.ratio_width, after.ratio_height), (1, 1), "the ratio is kept");
        assert!(after.size < 1000);
        assert_eq!(store.saves().len(), 1);

        env.vm.edit_undo();
        assert_eq!(stored(&env), Some(square_crop()));
        assert!(env.vm.is_cropping());
    }

    #[test]
    fn a_drag_without_the_lock_changes_the_shape_and_a_move_never_does() {
        let (mut env, _) = cropping_with(&[("a.jpg", cropped(0))]);
        assert!(env.vm.crop_keeps_ratio());
        env.vm.toggle_crop_ratio();

        pull(&mut env, (0, 1), 0.0, -0.5);
        env.vm.edit_drag_end();
        let flat = stored(&env).expect("a crop");
        assert!(flat.ratio_width > flat.ratio_height, "{flat:?}");

        pull(&mut env, (0, 0), 0.0, 0.1);
        env.vm.edit_drag_end();
        let moved = stored(&env).expect("a crop");
        assert_eq!(
            (moved.ratio_width, moved.ratio_height),
            (flat.ratio_width, flat.ratio_height)
        );
        assert_eq!(moved.size, flat.size);
        assert!(moved.offset_y > flat.offset_y);
    }

    #[test]
    fn escape_gives_the_old_crop_back_as_one_step_and_stays_in_develop() {
        let (mut env, _) = cropping_with(&[("a.jpg", cropped(0))]);
        pull(&mut env, (1, 1), -0.2, -0.2);
        env.vm.edit_drag_end();
        pull(&mut env, (-1, -1), 0.1, 0.1);
        env.vm.edit_drag_end();
        let changed = stored(&env);

        env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
        settle(&mut env);

        assert!(!env.vm.is_cropping());
        assert!(env.vm.is_edit_mode());
        assert_eq!(stored(&env), Some(square_crop()));
        env.vm.edit_undo();
        assert_eq!(stored(&env), changed);
    }

    #[test]
    fn escape_in_mid_drag_ends_only_the_drag() {
        let (mut env, _) = cropping_with(&[("a.jpg", cropped(0))]);
        pull(&mut env, (1, 1), -0.2, -0.2);

        assert!(env.vm.edit_drag_cancel().is_some());

        assert!(env.vm.is_cropping());
        assert_eq!(stored(&env), Some(square_crop()));
    }

    #[test]
    fn another_photo_keeps_the_crop_of_the_dragged_one_and_closes_the_frame() {
        let (mut env, store) = cropping_with(&[]);
        pull(&mut env, (1, 1), -0.5, -0.5);
        let crop = stored(&env);
        assert!(crop.is_some());

        env.vm.next();
        settle(&mut env);

        assert!(!env.vm.is_cropping());
        assert_eq!(stored(&env), None, "the next photo");
        assert_eq!(lock(&store.recipes).get("a.jpg").and_then(|recipe| recipe.crop), crop);
        assert_eq!(lock(&store.recipes).get("b.jpg"), None);
    }

    #[test]
    fn an_export_under_the_frame_contains_the_crop() {
        let (mut env, _) = cropping_with(&[("a.jpg", cropped(20))]);
        let exporter = Arc::new(FakeExporter::default());
        env.vm.set_exporter(exporter.clone());

        env.vm.export_current();
        settle(&mut env);

        let edits: Vec<EditLook> = lock(&exporter.requests)
            .iter()
            .map(|request| request.edit.clone())
            .collect();
        assert_eq!(edits, [EditLook::of(&cropped(20))]);
    }

    #[test]
    fn the_frame_leaves_the_vignette_out_and_an_export_keeps_it() {
        let mut recipe = cropped(20);
        recipe.develop.vignette.amount = -50;
        let (mut env, store) = editing_with(&[("a.jpg", recipe.clone())]);
        let exporter = Arc::new(FakeExporter::default());
        env.vm.set_exporter(exporter.clone());
        lock(&store.renders).clear();

        env.vm.apply_workspace_command(ReviewCommand::TOGGLE_CROP);
        settle(&mut env);

        // The frame is the only look without the crop.
        let frames: Vec<EditLook> = lock(&store.renders)
            .iter()
            .filter(|render| render.look.crop.is_none())
            .map(|render| render.look.clone())
            .collect();
        assert!(!frames.is_empty());
        for look in frames {
            assert_eq!(look.develop.vignette, Vignette::default());
            assert_eq!(look.tone.exposure, 20);
        }

        env.vm.export_current();
        settle(&mut env);

        let edits: Vec<EditLook> = lock(&exporter.requests)
            .iter()
            .map(|request| request.edit.clone())
            .collect();
        assert_eq!(edits, [EditLook::of(&recipe)]);
        assert_eq!(edits[0].develop.vignette.amount, -50);
    }

    #[test]
    fn before_after_closes_the_frame() {
        let (mut env, _) = cropping_with(&[("a.jpg", cropped(20))]);
        env.vm.toggle_before_after();
        assert!(!env.vm.is_cropping());
        assert!(env.vm.is_before_shown());
        assert_eq!(shown_tone(&env), None);
    }

    #[test]
    fn the_frame_opens_only_in_develop_of_the_workspace_and_ends_with_it() {
        let (mut env, _) = album(&[]);
        assert!(env.vm.toggle_crop().is_empty());
        assert!(!env.vm.is_cropping());

        let (mut env, _) = cropping_with(&[("a.jpg", cropped(20))]);
        let whole = shown_size(&env);
        env.vm.switch_layout();
        settle(&mut env);
        assert!(!env.vm.is_cropping());
        assert_ne!(shown_size(&env), whole);
        assert!(env.vm.toggle_crop().is_empty(), "Classic");

        let (mut env, _) = cropping_with(&[("a.jpg", cropped(20))]);
        env.vm.toggle_edit_mode();
        settle(&mut env);
        assert!(!env.vm.is_cropping());
        assert_ne!(shown_size(&env), whole);
    }

    fn grid(env: &MainEnv) -> Option<RectD> {
        match snapshot(env) {
            PanelSnapshot::Crop(snapshot) => snapshot.grid,
            other => panic!("not the crop panel: {other:?}"),
        }
    }

    fn hold(env: &mut MainEnv, param: EditParam, value: i32) {
        let (photo, epoch) = target(env);
        env.vm.edit_drag(&photo, epoch, param, value);
    }

    #[test]
    fn the_grid_lies_over_the_photo_only_while_the_straighten_slider_is_held() {
        let (mut env, _) = editing();
        assert_eq!(grid(&env), None);
        hold(&mut env, EditParam::Exposure, 20);
        assert_eq!(grid(&env), None, "another slider");

        hold(&mut env, EditParam::Straighten, 120);
        assert_eq!(grid(&env), Some(PHOTO));
        let unplaced = panels::read(PanelKind::Crop, &env.vm, &ShellSnapshot::default());
        assert!(matches!(
            unplaced,
            PanelSnapshot::Crop(crop::Snapshot { grid: None, .. })
        ));
        env.vm.edit_drag_end();
        assert_eq!(grid(&env), None, "released");

        hold(&mut env, EditParam::Straighten, 300);
        assert_eq!(grid(&env), Some(PHOTO));
        assert!(env.vm.edit_drag_cancel().is_some());
        assert_eq!(grid(&env), None, "cancelled");

        hold(&mut env, EditParam::Straighten, 300);
        env.vm.next();
        settle(&mut env);
        assert_eq!(grid(&env), None, "another photo");
    }

    #[test]
    fn a_drag_at_seven_degrees_keeps_the_pixels_the_frame_shows() {
        let (mut env, _) = cropping_with(&[]);
        let (photo, epoch) = target(&env);
        env.vm.edit_set(&photo, epoch, EditParam::Straighten, 700);
        settle(&mut env);
        let (kept, whole) = env.vm.crop_frame().expect("a frame");
        // The largest 3:2 rectangle inside the 6000x4000 photo turned by 7 degrees.
        assert_eq!(whole, (5104, 3403));
        assert_eq!(shown_size(&env), whole);
        assert_eq!((kept.width, kept.height), whole);

        pull(&mut env, (-1, -1), 0.25, 0.25);
        env.vm.edit_drag_end();
        settle(&mut env);

        let recipe = env.vm.edit_recipe().expect("a recipe");
        let crop = recipe.crop.expect("a crop");
        assert_eq!((crop.size, crop.offset_x, crop.offset_y), (750, 1000, 1000));
        let (kept, _) = env.vm.crop_frame().expect("a frame");
        assert_eq!((kept.x, kept.y, kept.width, kept.height), (1276, 851, 3828, 2552));
        env.vm.toggle_crop();
        settle(&mut env);
        assert_eq!(shown_size(&env), (kept.width, kept.height));

        // The same recipe on the pixels of a small photo of that shape: what is kept is the frame's part of the whole
        // straightened picture.
        let mut source = PixelBuffer::allocate(300, 200, PixelLayout::Bgr32).expect("a buffer");
        for (at, pixel) in source.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
            let (x, y) = (at % 300, at / 300);
            pixel.copy_from_slice(&[(x % 256) as u8, y as u8, ((x * 7 + y * 13) % 256) as u8, 255]);
        }
        let render = |look: EditLook| render_look(&source, &look).expect("rendered").expect("a picture");
        let all = render(EditLook {
            crop: None,
            ..EditLook::of(&recipe)
        });
        let cut = render(EditLook::of(&recipe));
        assert_eq!((all.width(), all.height()), (255, 170));
        assert_eq!((cut.width(), cut.height()), (191, 128));
        let rows = |buffer: &PixelBuffer, x: usize, y: usize, width: usize, height: usize| {
            let stride = usize::try_from(buffer.stride()).expect("a stride");
            buffer
                .bytes()
                .expect("bytes")
                .chunks(stride)
                .skip(y)
                .take(height)
                .flat_map(|row| row[x * 4..(x + width) * 4].to_vec())
                .collect::<Vec<u8>>()
        };
        assert_eq!(rows(&cut, 0, 0, 191, 128), rows(&all, 64, 42, 191, 128));
    }

    #[test]
    fn the_panel_has_nine_parts_only_while_the_frame_is_open() {
        let (env, _) = editing();
        assert!(items(&snapshot(&env)).is_empty());

        let (env, _) = cropping_with(&[]);
        let parts: Vec<CropPart> = items(&snapshot(&env))
            .iter()
            .filter_map(|item| match item.kind {
                ItemKind::CropPart(part) => Some(part),
                _ => None,
            })
            .collect();
        assert_eq!(parts, CropPart::ALL);
        let unplaced = panels::read(PanelKind::Crop, &env.vm, &ShellSnapshot::default());
        assert!(items(&unplaced).is_empty(), "no photo on screen yet");
    }

    #[test]
    fn the_frame_lies_on_the_photo_in_the_image_area() {
        let (env, _) = cropping_with(&[]);
        let PanelSnapshot::Crop(crop::Snapshot { frame: Some(frame), .. }) = snapshot(&env) else {
            panic!("no frame");
        };
        let (photo, kept) = crop::frame_rects(AREA, &frame);
        assert_eq!(
            (photo.x, photo.y, photo.width, photo.height),
            (250.0, 100.0, 600.0, 400.0)
        );
        assert_eq!(kept, photo, "no crop yet");
    }

    #[test]
    fn dragging_a_part_by_the_mouse_changes_the_crop_and_an_old_press_does_not() {
        let (mut env, _) = cropping_with(&[]);
        let shown = snapshot(&env);
        let corner = items(&shown).pop().expect("the last corner");
        let at = |x: f64, y: f64| PointD { x, y };
        let drag = Outcome::Drag {
            id: corner.id,
            from: at(850.0, 500.0),
            at: at(550.0, 300.0),
        };

        let action = panels::action(&drag, Some(corner.rect), &shown).expect("an action");
        panels::apply(&mut env.vm, &action);
        let half = stored(&env).expect("a crop");
        assert_eq!((half.size, half.offset_x, half.offset_y), (500, -1000, -1000));

        // The key ends the drag; the button is still held.
        env.vm.edit_undo();
        assert_eq!(stored(&env), None);
        panels::apply(&mut env.vm, &action);
        assert_eq!(stored(&env), None);
    }
}

/// The edit in the thumbnails of the cells (W16).
mod edited_thumbnails {
    use super::*;

    use pr_app::coordinators::metadata_index::PreloadGate;
    use pr_app::coordinators::thumbnail_loader::{
        Effort, Loaded, Thumb, ThumbOrigin, ThumbRequest, ThumbnailLoader, ThumbnailSource,
    };
    use pr_imaging::pixels::PixelLayout;

    struct Idle;

    impl PreloadGate for Idle {
        fn wait_idle(&self, _timeout: Duration) -> bool {
            true
        }
    }

    struct Pictures;

    impl ThumbnailSource for Pictures {
        fn load(&self, request: &ThumbRequest, _effort: Effort, _cancel: &CancelToken) -> Loaded {
            Loaded::Thumb(Thumb {
                pixels: Arc::new(PixelBuffer::allocate(THUMBNAIL, THUMBNAIL, PixelLayout::Bgr32).expect("pixels")),
                stat: request.stat,
                origin: ThumbOrigin::Preview,
            })
        }
    }

    /// Develop on the first photo, with the thumbnails of the first two on screen.
    fn with_cells(recipes: &[(&str, EditRecipe)]) -> (MainEnv, String, String) {
        let (mut env, _) = editing_with(recipes);
        let (first, second) = show_cells(&mut env);
        (env, first, second)
    }

    /// The thumbnails of the first two photos, on screen.
    fn show_cells(env: &mut MainEnv) -> (String, String) {
        let runner = env.runner.clone();
        env.vm.set_thumbnails(Box::new(move |report| {
            ThumbnailLoader::new(Arc::new(Pictures), Arc::new(Idle), runner, 1 << 20, report).ok()
        }));
        env.vm.set_thumbnail_delay(Arc::new(|_: Duration| {}));
        let paths = [0, 1].map(|index| env.vm.catalog().path_at(index).to_owned());
        refresh(env);
        let [first, second] = paths;
        (first, second)
    }

    /// What the window does after a change, until nothing is left to do.
    fn refresh(env: &mut MainEnv) {
        for _ in 0..4 {
            let visible = [0, 1]
                .map(|index| ThumbRequest {
                    path: env.vm.catalog().path_at(index).to_owned(),
                    stat: None,
                })
                .to_vec();
            env.vm.want_thumbnails(visible, Vec::new());
            // Not `settle`: a held slider is never idle.
            env.runner.run_all();
            env.pump();
        }
    }

    fn picture(env: &MainEnv, path: &str) -> i64 {
        env.vm.thumbnail_of(path).expect("a thumbnail").id()
    }

    #[test]
    fn an_edit_changes_the_picture_and_the_mark_of_its_own_cell_only() {
        let (mut env, first, second) = with_cells(&[]);
        let plain = [picture(&env, &first), picture(&env, &second)];
        assert!(!env.vm.photo_badge(&first).edited);

        env.vm.edit_adjust(1, false);
        refresh(&mut env);

        let edited = picture(&env, &first);
        assert_ne!(edited, plain[0]);
        assert_eq!(picture(&env, &second), plain[1]);
        assert!(env.vm.photo_badge(&first).edited);
        assert!(!env.vm.photo_badge(&second).edited);
        refresh(&mut env);
        assert_eq!(picture(&env, &first), edited, "drawn once");

        env.vm.edit_undo();
        refresh(&mut env);
        assert_eq!(picture(&env, &first), plain[0]);
        assert!(!env.vm.photo_badge(&first).edited);
    }

    #[test]
    fn a_thumbnail_is_drawn_without_sharpening_and_noise_reduction() {
        let (mut env, store) = editing();
        show_cells(&mut env);

        env.vm.edit_adjust(1, false);
        // The preview comes from a real thread, so the render for the screen may need longer than the cells.
        env.settle_until("the photo on screen", |_| {
            lock(&store.renders).iter().any(|render| !render.thumbnail)
        });
        refresh(&mut env);

        let renders = lock(&store.renders).clone();
        assert!(renders.iter().any(|render| render.thumbnail));
        assert!(renders.iter().any(|render| !render.thumbnail));
        for render in renders {
            assert_eq!(render.scale.is_off(), render.thumbnail, "{render:?}");
        }
    }

    #[test]
    fn a_stored_edit_shows_once_its_photo_was_read() {
        let recipes = [("a.jpg", toned(40)), ("b.jpg", toned(-20))];
        let (mut env, first, second) = with_cells(&recipes);
        assert!(env.vm.photo_badge(&first).edited, "read by Develop");
        assert!(!env.vm.photo_badge(&second).edited, "nothing is read for a cell");

        env.vm.next();
        settle(&mut env);
        refresh(&mut env);

        assert!(env.vm.photo_badge(&second).edited);
    }

    #[test]
    fn a_light_value_alone_changes_the_picture_and_marks_the_cell() {
        let (mut env, first, _) = with_cells(&[]);
        let plain = picture(&env, &first);
        let (photo, epoch) = target(&env);

        env.vm.edit_set(&photo, epoch, EditParam::Shadows, 30);
        refresh(&mut env);

        assert_ne!(picture(&env, &first), plain);
        assert!(env.vm.photo_badge(&first).edited);
    }

    #[test]
    fn a_batch_of_edited_thumbnails_changes_the_workspace_at_once() {
        let (mut env, first, second) = with_cells(&[]);
        let plain = picture(&env, &first);
        env.vm.edit_adjust(1, false);
        // What the edit started ends first; the cells are not listed again, so no thumbnail is drawn yet.
        for _ in 0..4 {
            env.runner.run_all();
            env.pump();
        }

        let visible = [first.clone(), second]
            .map(|path| ThumbRequest { path, stat: None })
            .to_vec();
        env.vm.want_thumbnails(visible, Vec::new());
        env.runner.run_all();
        let changes = env.pump();

        assert!(changes.workspace);
        assert_ne!(picture(&env, &first), plain);
    }

    #[test]
    fn a_held_slider_draws_the_thumbnail_at_its_end() {
        let (mut env, first, _) = with_cells(&[]);
        let plain = picture(&env, &first);

        drag(&mut env, 30);
        refresh(&mut env);
        assert_eq!(picture(&env, &first), plain);

        assert!(env.vm.edit_drag_end().workspace, "the window refreshes");
        refresh(&mut env);
        assert_ne!(picture(&env, &first), plain);
    }
}

/// The Tone curve panel (step D13): its graph, its sliders and what keeps them on screen.
mod curve_panel {
    use super::*;

    use pr_app::input::primitives::{PointD, RectD};
    use pr_app::workspace::builder::PanelBuilder;
    use pr_app::workspace::interact::Outcome;
    use pr_app::workspace::panels::{self, PanelAction, PanelKind, PanelSnapshot, ShellSnapshot, develop};
    use pr_app::workspace::scene::{ItemKind, SLIDER_KNOB_WIDTH, SceneItem};
    use pr_imaging::develop::lut::curve_points;

    fn snapshot(env: &MainEnv) -> PanelSnapshot {
        panels::read(PanelKind::Curve, &env.vm, &ShellSnapshot::default())
    }

    fn items(snapshot: &PanelSnapshot, language: &str) -> Vec<SceneItem> {
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 250.0,
            height: 600.0,
        };
        let mut builder = PanelBuilder::new(PanelKind::Curve.owner(), area, language);
        panels::build(snapshot, &mut builder);
        builder.finish(false).items
    }

    fn sliders(snapshot: &PanelSnapshot) -> Vec<SceneItem> {
        items(snapshot, "en")
            .into_iter()
            .filter(|item| matches!(item.kind, ItemKind::Slider { .. }))
            .collect()
    }

    fn graph(snapshot: &PanelSnapshot) -> [f32; 256] {
        items(snapshot, "en")
            .into_iter()
            .find_map(|item| match item.kind {
                ItemKind::Curve { points } => Some(*points),
                _ => None,
            })
            .expect("the graph")
    }

    /// The right end of `slider`.
    fn end(slider: &SceneItem) -> PointD {
        PointD {
            x: slider.rect.right() - SLIDER_KNOB_WIDTH / 2.0,
            y: slider.rect.y + 1.0,
        }
    }

    fn send(env: &mut MainEnv, snapshot: &PanelSnapshot, outcome: Outcome, rect: RectD) -> Option<PanelAction> {
        let action = panels::action(&outcome, Some(rect), snapshot)?;
        panels::apply(&mut env.vm, &action);
        Some(action)
    }

    fn curve(env: &MainEnv) -> Option<[i32; 3]> {
        env.vm.edit_recipe().map(|recipe| recipe.develop.curve)
    }

    #[test]
    fn the_panel_shows_the_graph_and_one_slider_per_point() {
        let (env, _) = album(&[]);
        assert!(items(&snapshot(&env), "en").is_empty(), "no recipe, no panel");

        let (env, _) = editing();
        for (language, title, first) in [
            ("en", "Tone curve", "Curve 25% 0"),
            ("vi", "Đường cong tông màu", "Curve 25% 0"),
        ] {
            let items = items(&snapshot(&env), language);
            let texts: Vec<&str> = items
                .iter()
                .filter_map(|item| match &item.kind {
                    ItemKind::Header { text, .. } | ItemKind::Label { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            // The row texts follow the language of the view model, the title that of the frame.
            assert_eq!(texts[..2], [title, first]);
            assert_eq!(texts.len(), 4);
        }
        let shown = snapshot(&env);
        assert_eq!(sliders(&shown).len(), 3);
        assert_eq!(graph(&shown), curve_points([0; 3]));
        let graph_item = items(&shown, "en")
            .into_iter()
            .find(|item| matches!(item.kind, ItemKind::Curve { .. }))
            .expect("the graph");
        assert!(!graph_item.kind.is_interactive());
    }

    #[test]
    fn the_graph_is_neutral_while_before_is_shown() {
        let mut recipe = EditRecipe::default();
        recipe.develop.curve = [20, -10, 30];
        let (mut env, _) = editing_with(&[("a.jpg", recipe)]);
        assert_eq!(graph(&snapshot(&env)), curve_points([20, -10, 30]));

        env.vm.set_before_after(true);
        assert_eq!(graph(&snapshot(&env)), curve_points([0; 3]));
        env.vm.set_before_after(false);
        assert_eq!(graph(&snapshot(&env)), curve_points([20, -10, 30]));
    }

    #[test]
    fn a_slider_of_the_curve_sets_its_point_as_one_step_and_the_graph_follows() {
        let (mut env, _) = editing();
        for (at, expected) in [(0, [100, 0, 0]), (1, [100, 100, 0]), (2, [100, 100, 100])] {
            let shown = snapshot(&env);
            let slider = sliders(&shown)[at].clone();
            let click = Outcome::Click {
                id: slider.id,
                at: end(&slider),
                ctrl: false,
                shift: false,
            };

            send(&mut env, &shown, click, slider.rect).expect("an action");

            assert_eq!(curve(&env), Some(expected));
            assert_eq!(graph(&snapshot(&env)), curve_points(expected));
        }
        env.vm.edit_undo();
        assert_eq!(curve(&env), Some([100, 100, 0]));

        let shown = snapshot(&env);
        let slider = sliders(&shown)[1].clone();
        let action = send(&mut env, &shown, Outcome::DoubleClick(slider.id), slider.rect);
        let Some(PanelAction::Curve(action)) = action else {
            panic!("no action of the curve panel");
        };
        assert_eq!(action.command, develop::Command::Clear(EditParam::CurveMiddle));
        assert_eq!(curve(&env), Some([100, 0, 0]));
    }

    #[test]
    fn a_slider_of_another_photo_is_refused() {
        let (mut env, _) = editing();
        let old = snapshot(&env);
        let slider = sliders(&old)[0].clone();
        env.vm.next();
        settle(&mut env);
        let click = Outcome::Click {
            id: slider.id,
            at: end(&slider),
            ctrl: false,
            shift: false,
        };

        send(&mut env, &old, click, slider.rect);

        assert_eq!(curve(&env), Some([0; 3]));
    }

    #[test]
    fn a_drag_of_the_curve_ends_when_its_panel_is_hidden() {
        let (mut env, _) = editing();
        let (photo, epoch) = target(&env);
        env.vm.edit_drag(&photo, epoch, EditParam::CurveHigh, 40);

        env.vm.want_panels(&[PanelKind::Curve]);
        assert_eq!(env.runner.count_of(DELAY), 0);
        env.vm.want_panels(&[PanelKind::Develop]);

        assert_eq!(env.runner.count_of(DELAY), 1);
    }
}

/// An edited RAW in Develop is shown from the full decode, as the export reads it (D16).
mod raw_full_decode {
    use super::*;

    use crate::support::main_env::EnvOptions;
    use crate::support::preview_fakes::{EmbeddedRawDecoder, SizedDecoder};
    use pr_app::workspace::layout::WorkspaceModule;
    use pr_core::model::{LoadingMode, RawFullDecode, RawPairMode};

    /// Two RAW files, the first on screen, with `recipes` stored; no edit mode yet.
    fn raw_album(
        layout: LayoutChoice,
        setting: RawFullDecode,
        recipes: &[(&str, EditRecipe)],
    ) -> (MainEnv, Arc<SizedDecoder>) {
        let (env, full, _) = raw_album_with(layout, setting, recipes, LoadingMode::Preview, true);
        (env, full)
    }

    fn raw_album_with(
        layout: LayoutChoice,
        setting: RawFullDecode,
        recipes: &[(&str, EditRecipe)],
        mode: LoadingMode,
        downscaled: bool,
    ) -> (MainEnv, Arc<SizedDecoder>, Arc<FakeStore>) {
        let full = SizedDecoder::new();
        let mut env = MainEnv::with_options(EnvOptions {
            decoder: Arc::new(EmbeddedRawDecoder { downscaled }),
            raw_full_decoder: Some(full.clone()),
            settings: Box::new(move |settings| {
                settings.loading_mode = Some(mode);
                settings.raw_full_decode = setting;
            }),
            catalog_builder: Some(Box::new(|photos: &std::path::Path| {
                let entries = ["a.cr2", "b.cr2"]
                    .iter()
                    .map(|name| {
                        let path = photos.join(name);
                        std::fs::write(&path, [0_u8; 64]).unwrap_or_else(|error| panic!("write: {error}"));
                        pr_core::catalog::types::CatalogEntry::new(path.to_string_lossy().into_owned())
                            .unwrap_or_else(|error| panic!("{error:?}"))
                    })
                    .collect();
                let mut catalog = pr_core::catalog::review_catalog::ReviewCatalog::new();
                catalog.reset(entries, RawPairMode::Separate, None);
                catalog
            })),
            ..EnvOptions::default()
        });
        let store = Arc::new(FakeStore::default());
        for (name, recipe) in recipes {
            lock(&store.recipes).insert((*name).to_owned(), recipe.clone());
        }
        let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
            Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
        });
        env.vm.set_develop(Arc::clone(&store) as Arc<dyn EditSource>, renderer);
        env.vm
            .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
        env.vm.set_workspace_store(
            Arc::new(NoWorkspaceFile),
            WorkspaceSettings {
                layout,
                ..WorkspaceSettings::default()
            },
        );
        env.vm.first();
        settle(&mut env);
        (env, full, store)
    }

    const BOTH: [(&str, i32); 2] = [("a.cr2", 40), ("b.cr2", 20)];

    fn edited() -> [(&'static str, EditRecipe); 2] {
        BOTH.map(|(name, exposure)| (name, toned(exposure)))
    }

    #[test]
    fn an_edited_raw_in_develop_is_shown_from_the_full_decode() {
        let (mut env, full) = raw_album(LayoutChoice::Workspace, RawFullDecode::OnZoom, &edited());
        assert_eq!(full.total_original_decodes(), 0, "not in Develop");

        env.vm.toggle_edit_mode();
        settle(&mut env);

        assert_eq!(full.total_original_decodes(), 1);
        assert!(env.vm.presenter().zoom_detail().is_showing_original());
        assert_eq!(shown_exposure(&env), Some(40), "the full decode with its edit");

        env.vm.next();
        settle(&mut env);

        assert_eq!(full.total_original_decodes(), 2);
        assert_eq!(shown_exposure(&env), Some(20));

        env.vm.show_module(WorkspaceModule::Library);
        settle(&mut env);
        env.vm.previous();
        settle(&mut env);

        assert_eq!(full.total_original_decodes(), 2, "the Library asks for none");
        assert!(!env.vm.presenter().zoom_detail().is_showing_original());
    }

    #[test]
    fn a_raw_asks_for_the_full_decode_once_it_is_edited() {
        let (mut env, full) = raw_album(LayoutChoice::Workspace, RawFullDecode::OnZoom, &[]);
        env.vm.toggle_edit_mode();
        settle(&mut env);
        assert_eq!(full.total_original_decodes(), 0, "unedited");

        env.vm.edit_adjust(1, false);
        settle(&mut env);

        assert_eq!(full.total_original_decodes(), 1);
    }

    #[test]
    fn an_edited_raw_stays_on_its_preview_with_the_setting_off() {
        let (mut env, full) = raw_album(LayoutChoice::Workspace, RawFullDecode::Never, &edited());

        env.vm.toggle_edit_mode();
        settle(&mut env);

        assert_eq!(full.total_original_decodes(), 0);
        assert!(!env.vm.presenter().zoom_detail().is_showing_original());
        assert_eq!(shown_exposure(&env), Some(40));
    }

    #[test]
    fn the_quick_edit_of_classic_asks_for_no_full_decode_until_the_layout_is_the_workspace() {
        let (mut env, full) = raw_album(LayoutChoice::Classic, RawFullDecode::OnZoom, &edited());

        env.vm.toggle_edit_mode();
        settle(&mut env);
        assert_eq!(full.total_original_decodes(), 0);

        env.vm.switch_layout();
        settle(&mut env);
        assert!(env.vm.is_edit_mode());
        assert_eq!(full.total_original_decodes(), 1);
    }

    #[test]
    fn a_preview_that_is_not_downscaled_still_gives_way_to_the_full_decode_in_develop() {
        let (mut env, full, _) = raw_album_with(
            LayoutChoice::Workspace,
            RawFullDecode::OnZoom,
            &edited(),
            LoadingMode::Original,
            false,
        );
        assert_eq!(full.total_original_decodes(), 0, "not in Develop");

        env.vm.toggle_edit_mode();
        settle(&mut env);

        assert_eq!(full.total_original_decodes(), 1);
        assert!(env.vm.presenter().zoom_detail().is_showing_original());
        assert_eq!(shown_exposure(&env), Some(40));
    }

    #[test]
    fn an_unedited_raw_with_a_preview_that_is_not_downscaled_asks_for_no_full_decode() {
        let (mut env, full, _) = raw_album_with(
            LayoutChoice::Workspace,
            RawFullDecode::OnZoom,
            &[],
            LoadingMode::Original,
            false,
        );

        env.vm.toggle_edit_mode();
        settle(&mut env);

        assert_eq!(full.total_original_decodes(), 0);
        assert!(!env.vm.presenter().zoom_detail().is_showing_original());
    }

    #[test]
    fn develop_that_closes_on_an_unreadable_edit_asks_for_no_more_full_decodes() {
        let (mut env, full, store) = raw_album_with(
            LayoutChoice::Workspace,
            RawFullDecode::OnZoom,
            &[("b.cr2", toned(20))],
            LoadingMode::Preview,
            true,
        );
        lock(&store.unreadable).push("a.cr2".to_owned());
        // The look of b becomes known.
        env.vm.next();
        settle(&mut env);
        env.vm.toggle_edit_mode();
        settle(&mut env);
        env.vm.toggle_edit_mode();
        settle(&mut env);
        env.vm.previous();
        settle(&mut env);
        assert_eq!(full.total_original_decodes(), 1);

        env.vm.toggle_edit_mode();
        settle(&mut env);
        assert!(!env.vm.is_edit_mode(), "the recipe cannot be read");
        env.vm.next();
        settle(&mut env);

        assert_eq!(full.total_original_decodes(), 1);
        assert!(!env.vm.presenter().zoom_detail().is_showing_original());
    }
}
