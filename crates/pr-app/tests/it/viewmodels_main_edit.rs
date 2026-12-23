//! Edit mode on `MainViewModel` (`docs/LIGHTROOM-PLAN.md`, E4), with a fake edit source, a fake renderer and a save
//! delay the test runs by hand. Rust-only, no C# counterpart.

use crate::support;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditSource, ToneRenderer, photo_changed};
use pr_app::coordinators::export::{ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::viewmodels::edit::EditParam;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::ToneRecipe;
use pr_imaging::pixels::PixelBufferError;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

const NAMES: [&str; 3] = ["a.jpg", "b.jpg", "c.jpg"];
const DELAY: &str = "PhotoReviewRs.EditDelay";
const OPEN: &str = "PhotoReviewRs.EditOpen";
const SAVE: &str = "PhotoReviewRs.EditSave";

/// The store in memory, by file name.
#[derive(Default)]
struct FakeStore {
    recipes: Mutex<HashMap<String, EditRecipe>>,
    /// Every save call, in order: file name and exposure.
    saves: Mutex<Vec<(String, i32)>>,
    refuse_open: AtomicBool,
    fail_save: AtomicBool,
    /// Every save is refused as one for a replaced picture.
    replaced: AtomicBool,
    renders: Arc<AtomicUsize>,
}

impl FakeStore {
    fn saves(&self) -> Vec<(String, i32)> {
        lock(&self.saves).clone()
    }
}

impl EditSource for FakeStore {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        if self.refuse_open.load(Ordering::SeqCst) {
            return Err("damaged".to_owned());
        }
        Ok(EditHandle {
            recipe: lock(&self.recipes)
                .get(&MainEnv::leaf(photo))
                .copied()
                .unwrap_or_default(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        let name = MainEnv::leaf(photo);
        lock(&self.saves).push((name.clone(), handle.recipe.exposure));
        if self.fail_save.load(Ordering::SeqCst) {
            return Err(StoreError::Busy);
        }
        if self.replaced.load(Ordering::SeqCst) {
            return Err(photo_changed());
        }
        lock(&self.recipes).insert(name, handle.recipe);
        Ok(())
    }
}

/// A folder of three photos, opened on the first, with edits connected.
fn album() -> (MainEnv, Arc<FakeStore>) {
    let mut env = MainEnv::new();
    let store = Arc::new(FakeStore::default());
    let renders = Arc::clone(&store.renders);
    let renderer: ToneRenderer = Arc::new(move |_base: &PlatformImage, tone: &ToneRecipe| {
        renders.fetch_add(1, Ordering::SeqCst);
        Ok::<_, PixelBufferError>(Some(PlatformImage::Opaque(Arc::new(*tone))))
    });
    env.vm.set_develop(Arc::clone(&store) as Arc<dyn EditSource>, renderer);
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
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

/// Edit mode open and the recipe read; nothing else is pending.
fn editing() -> (MainEnv, Arc<FakeStore>) {
    let (mut env, store) = album();
    env.vm.toggle_edit_mode();
    settle(&mut env);
    (env, store)
}

fn exposure(env: &MainEnv) -> Option<i32> {
    env.vm.edit_recipe().map(|recipe| recipe.exposure)
}

fn saved(name: &str, exposure: i32) -> (String, i32) {
    (name.to_owned(), exposure)
}

#[test]
fn edit_mode_is_refused_without_edits_and_in_the_survey() {
    let mut env = MainEnv::new();
    let (folder, _) = env.images("album", &NAMES);
    env.open(&folder);
    env.vm.toggle_edit_mode();
    assert!(!env.vm.is_edit_mode(), "no edits connected");

    let (mut env, _) = album();
    env.vm.open_survey();
    settle(&mut env);
    env.vm.toggle_edit_mode();
    assert!(!env.vm.is_edit_mode());
}

#[test]
fn opening_the_survey_leaves_edit_mode_and_saves() {
    let (mut env, store) = editing();
    env.vm.edit_adjust(1, false);

    env.vm.open_survey();
    assert!(!env.vm.is_edit_mode());
    settle(&mut env);

    assert_eq!(store.saves(), [saved("a.jpg", 10)]);
}

#[test]
fn keys_before_the_recipe_is_read_change_nothing() {
    let (mut env, store) = album();
    env.vm.toggle_edit_mode();

    env.vm.edit_adjust(1, false);
    env.vm.edit_select(1);
    assert_eq!(env.vm.edit_recipe(), None);
    assert_eq!(env.vm.edit_param(), Some(EditParam::Exposure));
    settle(&mut env);

    assert_eq!(exposure(&env), Some(0));
    assert!(store.saves().is_empty());
}

#[test]
fn a_photo_that_cannot_be_read_closes_the_mode_with_a_message() {
    let (mut env, store) = album();
    store.refuse_open.store(true, Ordering::SeqCst);

    env.vm.toggle_edit_mode();
    settle(&mut env);

    assert!(!env.vm.is_edit_mode());
    assert_eq!(env.vm.status_text(), "a.jpg cannot be edited now (damaged).");
}

#[test]
fn a_change_shows_at_once_and_is_saved_only_after_the_delay() {
    let (mut env, store) = editing();

    env.vm.edit_adjust(1, false);
    env.vm.edit_adjust(1, true);
    assert_eq!(env.vm.status_text(), "Edit: Exposure +0.60");
    assert!(!env.vm.is_idle());
    env.settle_holding("the renders", &[DELAY], |env| !env.vm.presenter().is_developing());
    assert!(store.saves().is_empty());
    assert!(env.vm.current_image().is_some());

    settle(&mut env);

    assert_eq!(store.saves(), [saved("a.jpg", 60)], "one save, the last value");
}

#[test]
fn another_photo_saves_the_old_one_and_reads_the_new_one() {
    let (mut env, store) = editing();
    env.vm.edit_select(1);
    env.vm.edit_select(-1);
    env.vm.edit_adjust(1, false);

    env.vm.next();
    settle(&mut env);

    assert!(env.vm.is_edit_mode());
    assert_eq!(exposure(&env), Some(0));
    assert_eq!(store.saves(), [saved("a.jpg", 10)]);
}

#[test]
fn returning_before_the_save_ran_shows_the_waiting_values() {
    let (mut env, store) = editing();
    env.vm.edit_adjust(1, false);
    env.vm.next();
    env.settle_holding("the next photo", &[SAVE], |env| env.vm.current_index() == 1);
    env.vm.previous();
    env.settle_holding("the first photo", &[SAVE], |env| env.vm.current_index() == 0);

    assert_eq!(exposure(&env), Some(10));
    assert!(store.saves().is_empty());
    settle(&mut env);
    assert_eq!(store.saves(), [saved("a.jpg", 10)]);
}

#[test]
fn saves_never_run_at_the_same_time() {
    let (mut env, store) = editing();
    env.vm.edit_adjust(1, false);
    env.vm.next();
    env.settle_holding("the next recipe", &[SAVE], |env| env.vm.edit_recipe().is_some());
    env.vm.edit_adjust(-1, false);

    env.vm.flush_edit();

    assert_eq!(env.runner.count_of(SAVE), 1);
    settle(&mut env);
    assert_eq!(store.saves(), [saved("a.jpg", 10), saved("b.jpg", -10)]);
}

#[test]
fn another_folder_saves_and_closes_the_mode() {
    let (mut env, store) = editing();
    env.vm.edit_adjust(1, false);
    let (other, _) = env.images("other", &["x.jpg"]);

    env.open(&other);
    settle(&mut env);

    assert!(!env.vm.is_edit_mode());
    assert_eq!(store.saves(), [saved("a.jpg", 10)]);
}

#[test]
fn a_close_waits_until_the_change_is_saved() {
    let (mut env, store) = editing();
    env.vm.edit_adjust(1, false);
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);

    assert!(env.vm.defer_close_for_file_action());
    env.vm.show_close_deferred_status();
    assert_eq!(env.runner.count_of(SAVE), 1, "saved without the delay");
    assert!(
        !env.vm
            .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)))
    );
    env.settle_holding("the save to be held", &[SAVE], |_| true);
    assert!(!ran.load(Ordering::SeqCst));

    settle(&mut env);

    assert!(ran.load(Ordering::SeqCst));
    assert!(!env.vm.defer_close_for_file_action());
    assert_eq!(store.saves(), [saved("a.jpg", 10)]);
}

#[test]
fn a_save_that_fails_while_closing_is_shown_in_a_dialog() {
    let (mut env, store) = editing();
    store.fail_save.store(true, Ordering::SeqCst);
    env.vm.edit_adjust(1, false);
    assert!(env.vm.defer_close_for_file_action());
    env.vm.show_close_deferred_status();

    settle(&mut env);

    let errors = lock(&env.dialog.errors).clone();
    assert_eq!(errors.len(), 1);
    assert!(errors[0].1.contains("a.jpg"), "{errors:?}");
}

#[test]
fn reset_clears_one_parameter_or_all() {
    let (mut env, store) = editing();
    env.vm.edit_adjust(1, false);
    env.vm.edit_select(1);
    env.vm.edit_adjust(1, false);

    env.vm.edit_reset(false);
    assert_eq!(env.vm.edit_recipe().map(|r| (r.exposure, r.temperature)), Some((10, 0)));
    env.vm.edit_reset(true);
    assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));
    settle(&mut env);

    assert_eq!(store.saves(), [saved("a.jpg", 0)]);
}

#[test]
fn closing_the_mode_saves_and_clears_its_status() {
    let (mut env, store) = editing();
    env.vm.edit_adjust(1, false);

    env.vm.toggle_edit_mode();
    assert!(!env.vm.is_edit_mode());
    assert_ne!(env.vm.status_text(), "Edit: Exposure +0.10");
    settle(&mut env);

    assert_eq!(store.saves(), [saved("a.jpg", 10)]);
}

#[test]
fn a_recycled_photo_is_saved_and_the_next_one_is_edited() {
    let (mut env, store) = editing();
    env.vm.edit_adjust(1, false);

    env.vm.recycle();
    settle(&mut env);

    assert!(env.vm.is_edit_mode());
    assert_eq!(exposure(&env), Some(0));
    assert_eq!(store.saves(), [saved("a.jpg", 10)]);
}

#[test]
fn a_rename_during_the_read_reads_the_new_name() {
    let (mut env, _) = album();
    env.vm.toggle_edit_mode();
    assert_eq!(env.runner.count_of(OPEN), 1);
    let from = env.vm.catalog().paths()[0].clone();
    let to = from.replace("a.jpg", "z.jpg");
    std::fs::rename(&from, &to).expect("rename");
    let mut renames = pr_core::file_actions::rename::PathKeyMap::new();
    renames.insert(from, to);

    env.vm.on_files_renamed(&renames);

    assert_eq!(env.runner.count_of(OPEN), 2);
    settle(&mut env);
    assert!(env.vm.is_edit_mode());
    assert_eq!(exposure(&env), Some(0));
}

#[test]
fn a_failed_save_is_tried_again_when_the_photo_is_left() {
    let (mut env, store) = editing();
    store.fail_save.store(true, Ordering::SeqCst);
    env.vm.edit_adjust(1, false);
    settle(&mut env);
    assert_eq!(store.saves(), [saved("a.jpg", 10)], "no retry on its own");

    store.fail_save.store(false, Ordering::SeqCst);
    env.vm.next();
    settle(&mut env);

    assert_eq!(store.saves(), [saved("a.jpg", 10), saved("a.jpg", 10)]);
}

#[test]
fn a_failed_save_keeps_its_value_for_the_next_edit_of_the_photo() {
    let (mut env, store) = editing();
    store.fail_save.store(true, Ordering::SeqCst);
    env.vm.edit_adjust(1, false);
    settle(&mut env);
    env.vm.toggle_edit_mode();
    settle(&mut env);

    env.vm.toggle_edit_mode();

    assert_eq!(exposure(&env), Some(10));
}

#[test]
fn a_close_after_a_failed_save_tries_again() {
    let (mut env, store) = editing();
    store.fail_save.store(true, Ordering::SeqCst);
    env.vm.edit_adjust(1, false);
    settle(&mut env);
    store.fail_save.store(false, Ordering::SeqCst);

    assert!(env.vm.defer_close_for_file_action());
    env.vm.show_close_deferred_status();
    settle(&mut env);

    assert_eq!(store.saves(), [saved("a.jpg", 10), saved("a.jpg", 10)]);
    assert!(!env.vm.defer_close_for_file_action());
}

#[test]
fn a_close_does_not_wait_forever_for_a_save_that_keeps_failing() {
    let (mut env, store) = editing();
    store.fail_save.store(true, Ordering::SeqCst);
    env.vm.edit_adjust(1, false);
    settle(&mut env);

    assert!(env.vm.defer_close_for_file_action());
    env.vm.show_close_deferred_status();
    settle(&mut env);

    assert_eq!(lock(&env.dialog.errors).len(), 1);
    assert!(!env.vm.defer_close_for_file_action());
}

#[test]
fn a_save_for_a_replaced_picture_is_dropped_and_the_photo_read_again() {
    let (mut env, store) = editing();
    store.replaced.store(true, Ordering::SeqCst);
    env.vm.edit_adjust(1, false);
    settle(&mut env);

    assert!(env.vm.is_edit_mode());
    assert_eq!(exposure(&env), Some(0));
    assert!(env.vm.status_text().contains("a.jpg"), "{}", env.vm.status_text());
    env.vm.next();
    settle(&mut env);
    assert_eq!(store.saves(), [saved("a.jpg", 10)]);
}

#[test]
fn leaving_the_mode_before_the_delay_renders_the_zoomed_original() {
    let (mut env, store) = editing();
    env.viewer.borrow_mut().zoom_to_actual_size();
    env.vm.on_viewer_zoom_mode_changed();
    settle(&mut env);
    assert!(env.vm.presenter().zoom_detail().is_showing_original());
    env.vm.edit_adjust(1, false);
    env.settle_holding("the preview render", &[DELAY], |env| {
        !env.vm.presenter().is_developing()
    });
    assert_eq!(store.renders.load(Ordering::SeqCst), 1);

    env.vm.toggle_edit_mode();
    settle(&mut env);

    assert_eq!(store.renders.load(Ordering::SeqCst), 2);
}

/// Records the exposure of every export.
#[derive(Default)]
struct Exposures(Mutex<Vec<i32>>);

impl JpegExporter for Exposures {
    fn export(
        &self,
        request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        lock(&self.0).push(request.edit.tone.exposure);
        Err(ExportFailure::Canceled)
    }
}

#[test]
fn an_export_uses_the_edit_that_is_not_saved_yet() {
    let (mut env, store) = editing();
    let exporter = Arc::new(Exposures::default());
    env.vm.set_exporter(exporter.clone());

    // Before the save delay.
    env.vm.edit_adjust(1, true);
    let shown = exposure(&env).expect("recipe");
    assert!(shown != 0);
    env.vm.export_current();
    settle(&mut env);
    assert_eq!(*lock(&exporter.0), [shown]);

    // After a save that failed.
    store.fail_save.store(true, Ordering::SeqCst);
    env.vm.edit_adjust(1, true);
    let newer = exposure(&env).expect("recipe");
    settle(&mut env);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    env.vm.export_current();
    settle(&mut env);
    assert_eq!(*lock(&exporter.0), [shown, newer]);
}

// ---- the stored recipe on screen ----

fn store_recipe(store: &FakeStore, name: &str, exposure: i32) {
    let recipe = EditRecipe {
        exposure,
        ..EditRecipe::default()
    };
    lock(&store.recipes).insert(name.to_owned(), recipe);
}

/// The exposure the image on screen was rendered with; `None` for an unedited one.
fn shown_exposure(env: &MainEnv) -> Option<i32> {
    match env.vm.current_image()? {
        PlatformImage::Opaque(any) => any.downcast_ref::<ToneRecipe>().map(|tone| tone.exposure),
        PlatformImage::Pixels(_) => None,
    }
}

#[test]
fn edit_mode_shows_the_stored_recipe() {
    let (mut env, store) = album();
    store_recipe(&store, "a.jpg", 20);

    env.vm.toggle_edit_mode();
    settle(&mut env);

    assert_eq!(shown_exposure(&env), Some(20));
    assert_eq!(store.renders.load(Ordering::SeqCst), 1);
    assert!(store.saves().is_empty());
}

#[test]
fn edit_mode_on_an_unedited_photo_renders_nothing() {
    let (_env, store) = editing();

    assert_eq!(store.renders.load(Ordering::SeqCst), 0);
}

#[test]
fn edit_mode_renders_the_stored_recipe_on_the_zoomed_original() {
    let (mut env, store) = album();
    env.viewer.borrow_mut().zoom_to_actual_size();
    env.vm.on_viewer_zoom_mode_changed();
    settle(&mut env);
    assert!(env.vm.presenter().zoom_detail().is_showing_original());
    store_recipe(&store, "a.jpg", 20);

    env.vm.toggle_edit_mode();
    settle(&mut env);

    assert_eq!(shown_exposure(&env), Some(20));
    assert!(env.vm.presenter().zoom_detail().is_showing_original());
    assert_eq!(store.renders.load(Ordering::SeqCst), 1);
}
