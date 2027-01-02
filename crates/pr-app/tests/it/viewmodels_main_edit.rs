//! Edit mode on `MainViewModel` (`docs/LIGHTROOM-PLAN.md`, E4 and E5), with a fake edit source, a fake renderer and a save
//! delay the test runs by hand. Rust-only, no C# counterpart.

use crate::support;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{
    EditAnswer, EditHandle, EditLook, EditSource, LOCALS_LOST, ToneRenderer, photo_changed,
};
use pr_app::coordinators::export::{ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::input::review_command::ReviewCommand;
use pr_app::input::shortcut_router::SurveyKeys;
use pr_app::menus::edit::{EditAction, EditMenuState};
use pr_app::viewmodels::edit::EditParam;
use pr_app::viewmodels::main::ChangeSet;
use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Shape};
use pr_core::edit::preset::{Preset, PresetStore, PresetValues};
use pr_core::edit::recipe::{CropRecipe, DevelopTone, EditRecipe, Grain};
use pr_core::edit::store::Fingerprint;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::ToneRecipe;
use pr_imaging::develop::render::LookError;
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
    /// `b.jpg` is a copy of `a.jpg`: saving the latter stores both, and lookups answer from the store.
    copies: AtomicBool,
    /// What the next open returns: a read made before a save and delivered after it.
    stale_open: Mutex<Option<EditRecipe>>,
    /// Every open call, by file name.
    opens: Mutex<Vec<String>>,
    /// Opening this file panics.
    panic_on_open: Mutex<Option<String>>,
    renders: Arc<AtomicUsize>,
    /// Opening fails for lost masks until they are dropped.
    lost_locals: AtomicBool,
    /// Every rename the store was told of, as file names.
    retargeted: Mutex<Vec<(String, String)>>,
}

impl FakeStore {
    fn saves(&self) -> Vec<(String, i32)> {
        lock(&self.saves).clone()
    }

    fn opens(&self) -> Vec<String> {
        lock(&self.opens).clone()
    }
}

impl EditSource for FakeStore {
    fn lookup(&self, photo: &str) -> EditAnswer {
        let recipe = lock(&self.recipes).get(&MainEnv::leaf(photo)).cloned();
        match recipe {
            Some(recipe) if self.copies.load(Ordering::SeqCst) => EditAnswer::Edit(EditLook::of(&recipe)),
            _ => EditAnswer::Unchanged,
        }
    }

    fn reset(&self) {}

    fn retarget(&self, renames: &pr_core::file_actions::rename::PathKeyMap) {
        lock(&self.retargeted).extend(
            renames
                .iter()
                .map(|(from, to)| (MainEnv::leaf(from), MainEnv::leaf(to))),
        );
    }

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        let name = MainEnv::leaf(photo);
        lock(&self.opens).push(name.clone());
        let panics = lock(&self.panic_on_open).as_deref() == Some(name.as_str());
        assert!(!panics, "the open of {name} fails");
        if self.refuse_open.load(Ordering::SeqCst) {
            return Err("damaged".to_owned());
        }
        if self.lost_locals.load(Ordering::SeqCst) {
            return Err(LOCALS_LOST.to_owned());
        }
        let stale = lock(&self.stale_open).take();
        Ok(EditHandle {
            recipe: stale.unwrap_or_else(|| {
                lock(&self.recipes)
                    .get(&MainEnv::leaf(photo))
                    .cloned()
                    .unwrap_or_default()
            }),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn drop_locals(&self, _photo: &str) -> Result<(), StoreError> {
        self.lost_locals.store(false, Ordering::SeqCst);
        Ok(())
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
        if name == "a.jpg" && self.copies.load(Ordering::SeqCst) {
            lock(&self.recipes).insert("b.jpg".to_owned(), handle.recipe.clone());
        }
        lock(&self.recipes).insert(name, handle.recipe.clone());
        Ok(())
    }
}

/// A folder of three photos, opened on the first, with edits connected.
fn album() -> (MainEnv, Arc<FakeStore>) {
    let mut env = MainEnv::new();
    let store = Arc::new(FakeStore::default());
    let renders = Arc::clone(&store.renders);
    let renderer: ToneRenderer = Arc::new(
        move |_base: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
            renders.fetch_add(1, Ordering::SeqCst);
            Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
        },
    );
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
fn route_state_follows_edit_mode_and_the_survey() {
    let (mut env, _) = editing();
    let route = env.vm.route_state();
    assert!(route.has_image && route.is_edit_mode);
    assert!(!route.rating_enabled && !route.is_compare_visible);
    assert_eq!(route.survey, SurveyKeys::Closed);

    env.vm.open_survey();
    settle(&mut env);

    let route = env.vm.route_state();
    assert!(!route.is_edit_mode && route.is_compare_visible);
    assert_eq!(route.survey, SurveyKeys::Open);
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
    let (mut env, store) = album();
    env.vm.toggle_edit_mode();
    assert_eq!(env.runner.count_of(OPEN), 1);
    let from = env.vm.catalog().paths()[0].clone();
    let to = from.replace("a.jpg", "z.jpg");
    std::fs::rename(&from, &to).expect("rename");
    let mut renames = pr_core::file_actions::rename::PathKeyMap::new();
    renames.insert(from, to);

    env.vm.on_files_renamed(&renames);

    assert_eq!(env.runner.count_of(OPEN), 1, "the waiting read is replaced");
    settle(&mut env);
    assert_eq!(store.opens(), ["z.jpg"]);
    assert_eq!(*lock(&store.retargeted), [("a.jpg".to_owned(), "z.jpg".to_owned())]);
    assert!(env.vm.is_edit_mode());
    assert_eq!(exposure(&env), Some(0));
}

#[test]
fn photos_passed_while_a_read_waits_are_not_read() {
    let (mut env, store) = album();
    lock(&store.recipes).insert(
        "c.jpg".to_owned(),
        EditRecipe {
            exposure: 30,
            ..EditRecipe::default()
        },
    );
    env.vm.toggle_edit_mode();

    let mut at = 0;
    for to in [1, 2, 1, 0, 1, 2, 1, 0, 1, 2] {
        if to > at {
            env.vm.next();
        } else {
            env.vm.previous();
        }
        at = to;
        env.settle_holding("the photo", &[OPEN], |env| {
            env.vm
                .presenter()
                .current_presented_path()
                .map(MainEnv::leaf)
                .as_deref()
                == Some(NAMES[to])
        });
    }
    assert_eq!(env.runner.count_of(OPEN), 1);
    assert!(store.opens().is_empty());
    settle(&mut env);

    assert_eq!(store.opens(), ["c.jpg"]);
    assert_eq!(exposure(&env), Some(30));
}

#[test]
fn a_read_that_panics_or_fails_does_not_stop_the_next_one() {
    let (mut env, store) = album();
    *lock(&store.panic_on_open) = Some("a.jpg".to_owned());
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert!(!env.vm.is_edit_mode());

    store.refuse_open.store(true, Ordering::SeqCst);
    env.vm.next();
    settle(&mut env);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert!(!env.vm.is_edit_mode());

    store.refuse_open.store(false, Ordering::SeqCst);
    env.vm.toggle_edit_mode();
    settle(&mut env);

    assert_eq!(exposure(&env), Some(0));
    assert_eq!(store.opens(), ["a.jpg", "b.jpg", "b.jpg"]);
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

// ---- E5: the panel, the "Quick edit" submenu, presets and copy/paste --------------------------------------------------------

const PRESETS: &str = "PhotoReviewRs.Presets";

/// Edit mode open on the first photo, with `presets.json` under the test root; `prepare` runs before the mode opens.
fn editing_with_presets(prepare: impl FnOnce(&FakeStore, &PresetStore)) -> (MainEnv, Arc<FakeStore>, Arc<PresetStore>) {
    let (mut env, store) = album();
    let presets = Arc::new(PresetStore::new(Arc::new(PhysicalFileSystem), presets_file(&env)));
    env.vm.set_preset_store(Arc::clone(&presets));
    prepare(&store, &presets);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    (env, store, presets)
}

fn presets_file(env: &MainEnv) -> PathBuf {
    env.root.join("data").join("presets.json")
}

fn menu(env: &MainEnv) -> EditMenuState {
    env.vm.edit_menu_state().expect("a quick edit menu")
}

/// An entry of the submenu, opened now.
fn choose(env: &mut MainEnv, action: &EditAction) -> ChangeSet {
    let state = menu(env);
    env.vm.apply_edit_action(&state.photo, state.folder_epoch, action)
}

fn values(exposure: i32, temperature: i32) -> PresetValues {
    PresetValues {
        exposure,
        temperature,
        ..PresetValues::default()
    }
}

fn preset(name: &str, values: PresetValues) -> Preset {
    Preset {
        name: name.to_owned(),
        values,
    }
}

fn answer_name(env: &MainEnv, name: Option<&str>) {
    *lock(&env.dialog.text_answer) = name.map(str::to_owned);
}

fn confirmations(env: &MainEnv) -> Vec<(String, String)> {
    lock(&env.dialog.confirmations).clone()
}

fn crop() -> CropRecipe {
    CropRecipe {
        ratio_width: 3,
        ratio_height: 2,
        size: 900,
        offset_x: -100,
        offset_y: 50,
    }
}

#[test]
fn copy_on_one_photo_and_paste_on_the_next_saves_the_four_values_and_keeps_the_crop() {
    let (mut env, store, _) = editing_with_presets(|store, _| {
        let cropped = EditRecipe {
            exposure: 30,
            crop: Some(crop()),
            ..EditRecipe::default()
        };
        lock(&store.recipes).insert("b.jpg".to_owned(), cropped);
    });
    env.vm.edit_adjust(1, false);
    env.vm.edit_select(1);
    env.vm.edit_adjust(1, false);
    choose(&mut env, &EditAction::Copy);
    env.vm.next();
    settle(&mut env);

    let changes = choose(&mut env, &EditAction::Paste);
    assert!(changes.metadata, "the panel repaints");
    settle(&mut env);

    let pasted = EditRecipe {
        exposure: 10,
        temperature: 5,
        crop: Some(crop()),
        ..EditRecipe::default()
    };
    assert_eq!(lock(&store.recipes).get("b.jpg").cloned(), Some(pasted));
    assert_eq!(store.saves(), [saved("a.jpg", 10), saved("b.jpg", 10)]);
}

#[test]
fn paste_is_offered_only_after_a_copy_and_the_copy_survives_leaving_edit_mode() {
    let (mut env, _, _) = editing_with_presets(|_, _| {});
    assert!(menu(&env).ready);
    assert!(!menu(&env).can_paste);

    choose(&mut env, &EditAction::Copy);
    assert_eq!(env.vm.status_text(), "Edit settings copied.");
    choose(&mut env, &EditAction::Toggle);
    assert!(!env.vm.is_edit_mode());
    assert!(!menu(&env).editing && !menu(&env).can_paste);
    assert_ne!(env.vm.status_text(), "Edit settings copied.");
    choose(&mut env, &EditAction::Toggle);
    settle(&mut env);

    assert!(menu(&env).editing && menu(&env).can_paste);
}

#[test]
fn applying_a_preset_sets_all_four_values_and_never_the_crop() {
    let (mut env, store, _) = editing_with_presets(|store, presets| {
        let cropped = EditRecipe {
            tint: 40,
            crop: Some(crop()),
            ..EditRecipe::default()
        };
        lock(&store.recipes).insert("a.jpg".to_owned(), cropped);
        presets.save("Warm", values(20, 15), None).expect("save");
    });
    assert_eq!(menu(&env).presets, [preset("Warm", values(20, 15))]);

    choose(&mut env, &EditAction::ApplyPreset(values(20, 15)));
    settle(&mut env);

    let applied = EditRecipe {
        exposure: 20,
        temperature: 15,
        crop: Some(crop()),
        ..EditRecipe::default()
    };
    assert_eq!(env.vm.edit_recipe(), Some(applied.clone()));
    assert_eq!(lock(&store.recipes).get("a.jpg").cloned(), Some(applied));
}

fn grain_values(amount: i8) -> PresetValues {
    PresetValues {
        develop: DevelopTone {
            grain: Grain {
                amount,
                ..Grain::default()
            },
            ..DevelopTone::default()
        },
        ..PresetValues::default()
    }
}

/// The recipe with grain of `amount` and the seed of the fake picture, whose hash is all zeros.
fn grained(amount: i8) -> EditRecipe {
    let mut recipe = EditRecipe::default();
    recipe.develop.grain = Grain {
        amount,
        seed: 1,
        ..Grain::default()
    };
    recipe
}

#[test]
fn the_first_grain_gets_the_seed_of_the_photo_and_is_undone_and_redone() {
    let (mut env, store, _) = editing_with_presets(|_, _| {});

    choose(&mut env, &EditAction::ApplyPreset(grain_values(20)));
    settle(&mut env);
    assert_eq!(env.vm.edit_recipe(), Some(grained(20)));

    env.vm.edit_undo();
    settle(&mut env);
    assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));

    env.vm.edit_redo();
    settle(&mut env);
    assert_eq!(env.vm.edit_recipe(), Some(grained(20)));

    // A second preset keeps the seed, and its step is taken back to the first.
    choose(&mut env, &EditAction::ApplyPreset(grain_values(50)));
    settle(&mut env);
    assert_eq!(env.vm.edit_recipe(), Some(grained(50)));
    env.vm.edit_undo();
    settle(&mut env);
    assert_eq!(env.vm.edit_recipe(), Some(grained(20)));
    env.vm.flush_edit();
    settle(&mut env);
    assert_eq!(lock(&store.recipes).get("a.jpg").cloned(), Some(grained(20)));
}

#[test]
fn pasted_grain_gets_a_seed_and_its_step_is_undone_and_redone() {
    let (mut env, _, _) = editing_with_presets(|store, _| {
        let mut source = grained(40);
        source.develop.grain.seed = 1234;
        lock(&store.recipes).insert("a.jpg".to_owned(), source);
    });
    choose(&mut env, &EditAction::Copy);
    env.vm.next();
    settle(&mut env);

    choose(&mut env, &EditAction::Paste);
    settle(&mut env);
    // Not the seed of the copied photo.
    assert_eq!(env.vm.edit_recipe(), Some(grained(40)));

    env.vm.edit_undo();
    settle(&mut env);
    assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));
    env.vm.edit_redo();
    settle(&mut env);
    assert_eq!(env.vm.edit_recipe(), Some(grained(40)));
}

#[test]
fn saving_a_preset_writes_it_and_it_is_in_the_menu() {
    let (mut env, _, presets) = editing_with_presets(|_, _| {});
    env.vm.edit_adjust(1, false);
    answer_name(&env, Some("  Warm  "));

    choose(&mut env, &EditAction::SavePreset);
    settle(&mut env);

    let expected = [preset("Warm", values(10, 0))];
    assert_eq!(presets.load().expect("load"), expected);
    assert_eq!(menu(&env).presets, expected);
    assert_eq!(env.vm.status_text(), "Preset \"Warm\" saved.");
    assert_eq!(
        *lock(&env.dialog.text_prompts),
        [("Save preset".to_owned(), String::new())]
    );
    assert!(confirmations(&env).is_empty());
}

fn replace_warm(agree: bool) -> (MainEnv, Arc<PresetStore>) {
    let (mut env, _, presets) = editing_with_presets(|_, presets| {
        presets.save("Warm", values(50, 0), None).expect("save");
    });
    env.vm.edit_adjust(1, false);
    answer_name(&env, Some("warm"));
    env.dialog.confirm_answer.store(agree, Ordering::SeqCst);
    choose(&mut env, &EditAction::SavePreset);
    settle(&mut env);
    assert_eq!(
        confirmations(&env),
        [("Save preset".to_owned(), "Replace the preset \"Warm\"?".to_owned())]
    );
    (env, presets)
}

#[test]
fn replacing_a_name_asks_and_no_keeps_the_stored_values() {
    let (_env, presets) = replace_warm(false);

    assert_eq!(presets.load().expect("load"), [preset("Warm", values(50, 0))]);
}

#[test]
fn replacing_a_name_asks_and_yes_writes_the_new_values() {
    let (env, presets) = replace_warm(true);

    assert_eq!(presets.load().expect("load"), [preset("warm", values(10, 0))]);
    assert_eq!(menu(&env).presets, [preset("warm", values(10, 0))]);
}

#[test]
fn a_preset_changed_while_the_question_was_open_is_asked_about_again() {
    let (mut env, _, presets) = editing_with_presets(|_, presets| {
        presets.save("Warm", values(50, 0), None).expect("save");
    });
    env.vm.edit_adjust(1, false);
    answer_name(&env, Some("Warm"));
    let other = Arc::clone(&presets);
    let mut changed = false;
    *lock(&env.dialog.on_confirm) = Some(Box::new(move || {
        if !std::mem::replace(&mut changed, true) {
            let old = preset("Warm", values(50, 0));
            other.save("Warm", values(70, 0), Some(&old)).expect("other window");
        }
    }));

    choose(&mut env, &EditAction::SavePreset);
    settle(&mut env);

    assert_eq!(confirmations(&env).len(), 2);
    assert_eq!(presets.load().expect("load"), [preset("Warm", values(10, 0))]);
}

#[test]
fn deleting_a_preset_asks_and_no_keeps_it() {
    for agree in [false, true] {
        let (mut env, _, presets) = editing_with_presets(|_, presets| {
            presets.save("Warm", values(50, 0), None).expect("save");
        });
        env.dialog.confirm_answer.store(agree, Ordering::SeqCst);

        choose(&mut env, &EditAction::DeletePreset(preset("Warm", values(50, 0))));
        settle(&mut env);

        assert_eq!(confirmations(&env).len(), 1);
        assert_eq!(presets.load().expect("load").is_empty(), agree);
        assert_eq!(menu(&env).presets.is_empty(), agree);
    }
}

#[test]
fn renaming_and_updating_a_preset_write_it() {
    let (mut env, _, presets) = editing_with_presets(|_, presets| {
        presets.save("Warm", values(50, 0), None).expect("save");
    });
    answer_name(&env, Some(" Hot "));

    choose(&mut env, &EditAction::RenamePreset(preset("Warm", values(50, 0))));
    settle(&mut env);

    assert_eq!(presets.load().expect("load"), [preset("Hot", values(50, 0))]);
    assert_eq!(env.vm.status_text(), "Preset renamed to \"Hot\".");

    env.vm.edit_adjust(1, false);
    env.dialog.confirm_answer.store(true, Ordering::SeqCst);
    choose(&mut env, &EditAction::UpdatePreset(preset("Hot", values(50, 0))));
    settle(&mut env);

    assert_eq!(presets.load().expect("load"), [preset("Hot", values(10, 0))]);
}

#[test]
fn a_cancelled_or_invalid_name_writes_nothing() {
    let (mut env, _, _) = editing_with_presets(|_, _| {});

    answer_name(&env, None);
    choose(&mut env, &EditAction::SavePreset);
    assert_eq!(env.runner.count_of(PRESETS), 0);
    answer_name(&env, Some("   "));
    choose(&mut env, &EditAction::SavePreset);
    assert_eq!(env.runner.count_of(PRESETS), 0);
    assert_eq!(env.vm.status_text(), "A preset name has 1 to 64 characters.");

    assert!(!presets_file(&env).exists());
}

#[test]
fn a_damaged_presets_file_is_reported_on_save_and_left_as_it_is() {
    let (mut env, _) = album();
    let file = presets_file(&env);
    std::fs::create_dir_all(env.root.join("data")).expect("folder");
    std::fs::write(&file, "not json").expect("write");
    env.vm
        .set_preset_store(Arc::new(PresetStore::new(Arc::new(PhysicalFileSystem), file.clone())));
    env.vm.toggle_edit_mode();
    settle(&mut env);
    answer_name(&env, Some("Warm"));

    choose(&mut env, &EditAction::SavePreset);
    settle(&mut env);

    let status = env.vm.status_text();
    assert!(status.starts_with("The preset \"Warm\" was not saved"), "{status}");
    assert_eq!(std::fs::read_to_string(&file).expect("read"), "not json");
}

#[test]
fn a_presets_file_that_cannot_be_read_is_told_when_edit_mode_opens() {
    // The presets read finishes before the recipe read, then after it.
    for hold in [&[][..], &[PRESETS][..]] {
        let (mut env, _) = album();
        let file = presets_file(&env);
        std::fs::create_dir_all(env.root.join("data")).expect("folder");
        std::fs::write(&file, "not json").expect("write");
        env.vm
            .set_preset_store(Arc::new(PresetStore::new(Arc::new(PhysicalFileSystem), file)));
        env.vm.toggle_edit_mode();
        env.settle_holding("the held jobs", hold, |_| false);
        settle(&mut env);

        assert!(menu(&env).ready);
        assert_eq!(
            env.vm.status_text(),
            "The presets could not be read (presets.json is damaged and is left as it is; rename or delete it)."
        );
    }
}

#[test]
fn a_window_close_waits_for_a_preset_save_and_does_not_ask_to_replace() {
    let (mut env, _, presets) = editing_with_presets(|_, presets| {
        presets.save("Warm", values(50, 0), None).expect("save");
    });
    answer_name(&env, Some("Warm"));
    choose(&mut env, &EditAction::SavePreset);
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);

    assert!(env.vm.defer_close_for_file_action());
    assert!(
        !env.vm
            .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)))
    );
    env.settle_holding("the preset save to be held", &[PRESETS], |_| true);
    assert!(!ran.load(Ordering::SeqCst));
    settle(&mut env);

    assert!(ran.load(Ordering::SeqCst));
    assert!(confirmations(&env).is_empty());
    let errors = lock(&env.dialog.errors).clone();
    assert_eq!(errors.len(), 1);
    assert!(errors[0].1.contains("Warm"), "{errors:?}");
    assert!(errors[0].1.contains("(the name is already used)"), "{errors:?}");
    assert_eq!(presets.load().expect("load"), [preset("Warm", values(50, 0))]);
}

#[test]
fn an_action_of_a_menu_opened_on_another_photo_or_folder_does_nothing() {
    let (mut env, store, _) = editing_with_presets(|_, _| {});
    let old = menu(&env);
    env.vm.next();
    settle(&mut env);

    env.vm
        .apply_edit_action(&old.photo, old.folder_epoch, &EditAction::ApplyPreset(values(20, 0)));
    assert!(
        env.vm.status_text().starts_with("Not done:"),
        "{}",
        env.vm.status_text()
    );
    assert_eq!(exposure(&env), Some(0));

    let old = menu(&env);
    let (other, _) = env.images("other", &["x.jpg"]);
    env.open(&other);
    env.vm
        .apply_edit_action(&old.photo, old.folder_epoch, &EditAction::Toggle);
    settle(&mut env);

    assert!(!env.vm.is_edit_mode());
    assert!(store.saves().is_empty());
}

#[test]
fn the_menu_is_absent_without_edits_and_in_the_survey() {
    let mut env = MainEnv::new();
    let (folder, _) = env.images("album", &NAMES);
    env.open(&folder);
    assert!(env.vm.edit_menu_state().is_none(), "no edits connected");

    let (mut env, _) = album();
    let state = menu(&env);
    assert!(!state.editing && !state.ready && !state.presets_enabled);
    env.vm.open_survey();
    settle(&mut env);
    assert!(env.vm.edit_menu_state().is_none());
}

#[test]
fn the_panel_model_follows_the_parameter_and_values_and_is_gone_outside_edit_mode() {
    let (mut env, _) = album();
    assert_eq!(env.vm.overlay_model().edit_panel, None);
    env.vm.toggle_edit_mode();
    assert_eq!(env.vm.overlay_model().edit_panel, None, "not read yet");
    settle(&mut env);
    let panel = env.vm.overlay_model().edit_panel.expect("panel");
    assert_eq!(panel.title, "Quick edit");
    assert_eq!(
        panel.rows,
        [
            "▸ Exposure 0.00",
            "Temperature 0",
            "Tint 0",
            "Contrast 0",
            "Highlights 0",
            "Shadows 0",
            "Whites 0",
            "Blacks 0"
        ]
    );

    env.vm.edit_adjust(1, true);
    env.vm.edit_select(1);
    env.vm.edit_adjust(-1, false);
    env.format.use_language(true);
    let panel = env.vm.overlay_model().edit_panel.expect("panel");
    assert_eq!(panel.title, "Chỉnh nhanh");
    assert_eq!(
        panel.rows,
        [
            "Phơi sáng +0.50",
            "▸ Nhiệt độ màu -5",
            "Sắc độ 0",
            "Tương phản 0",
            "Vùng sáng 0",
            "Vùng tối 0",
            "Điểm trắng 0",
            "Điểm đen 0"
        ]
    );

    env.vm.toggle_edit_mode();
    assert_eq!(env.vm.overlay_model().edit_panel, None);
}

#[test]
fn the_panel_model_shows_eight_rows_around_the_chosen_value() {
    let (mut env, _) = editing();
    let shown = |env: &MainEnv| {
        let rows = env.vm.overlay_model().edit_panel.expect("panel").rows;
        let chosen = rows.iter().find(|row| row.starts_with("▸ ")).cloned();
        (rows.len(), rows[0].clone(), chosen.expect("a chosen row"))
    };
    let expect = |first: &str, chosen: &str| (8, first.to_owned(), chosen.to_owned());

    env.vm.apply_edit_command(ReviewCommand::edit_select_group(1));
    assert_eq!(shown(&env), expect("Temperature 0", "▸ Highlights 0"));
    env.vm.apply_edit_command(ReviewCommand::edit_select_group(1));
    assert_eq!(shown(&env), expect("Shadows 0", "▸ Vibrance 0"));
    env.vm.apply_edit_command(ReviewCommand::edit_select_group(1));
    assert_eq!(shown(&env), expect("Blacks 0", "▸ Local contrast 0"));
    env.vm.apply_edit_command(ReviewCommand::edit_select_group(1));
    assert_eq!(shown(&env), expect("Local contrast 0", "▸ Curve 25% 0"));
    env.vm.apply_edit_command(ReviewCommand::edit_select_group(1));
    assert_eq!(shown(&env), expect("Curve 25% 0", "▸ Red hue 0"));
    env.vm.apply_edit_command(ReviewCommand::edit_select_group(1));
    assert_eq!(shown(&env), expect("Blue hue 0", "▸ Red saturation 0"));
    env.vm.apply_edit_command(ReviewCommand::edit_select_group(1));
    assert_eq!(shown(&env), expect("Blue saturation 0", "▸ Red luminance 0"));
    env.vm.apply_edit_command(ReviewCommand::edit_select_group(1));
    assert_eq!(shown(&env), expect("Blue luminance 0", "▸ Sharpening 0"));
    env.vm.apply_edit_command(ReviewCommand::edit_select_group(1));
    assert_eq!(shown(&env), expect("Sharpening threshold 0", "▸ Vignette 0"));
    env.vm.apply_edit_command(ReviewCommand::edit_select_group(1));
    assert_eq!(shown(&env), expect("Vignette 0", "▸ Crop ratio Original"));
    env.vm.apply_edit_command(ReviewCommand::edit_select_group(1));
    assert_eq!(env.vm.edit_param(), Some(EditParam::CropRatio), "the last group");
    env.vm.apply_edit_command(ReviewCommand::edit_select_group(-1));
    assert_eq!(env.vm.edit_param(), Some(EditParam::VignetteAmount));
}

#[test]
fn edit_mode_keeps_the_status_needing_attention() {
    let (mut env, _) = editing();
    env.vm.set_status_text("");
    assert!(env.vm.status_needs_attention());

    env.vm.toggle_edit_mode();

    assert!(!env.vm.status_needs_attention());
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

// ---- a copy of the picture being saved --------------------------------------------------------------------------------

/// `a.jpg` is changed and left for its copy `b.jpg`; the save and the read of `b.jpg` both still wait.
fn leaving_for_the_copy() -> (MainEnv, Arc<FakeStore>) {
    let (mut env, store) = editing();
    store.copies.store(true, Ordering::SeqCst);
    env.vm.edit_adjust(1, false);
    env.vm.next();
    env.settle_holding("the copy", &[SAVE, OPEN], |env| {
        env.vm.current_index() == 1 && env.runner.count_of(OPEN) == 1
    });
    (env, store)
}

#[test]
fn a_read_of_a_copy_made_before_the_save_and_delivered_after_it_is_discarded() {
    let (mut env, store) = leaving_for_the_copy();
    let exporter = Arc::new(Exposures::default());
    env.vm.set_exporter(exporter.clone());
    *lock(&store.stale_open) = Some(EditRecipe::default());

    assert!(env.runner.run_tagged(SAVE));
    assert!(env.runner.run_tagged(OPEN));
    settle(&mut env);

    assert_eq!(exposure(&env), Some(10));
    assert_eq!(shown_exposure(&env), Some(10));
    env.vm.export_current();
    settle(&mut env);
    assert_eq!(*lock(&exporter.0), [10]);
}

#[test]
fn a_copy_read_before_the_save_ended_is_read_again_and_the_keys_start_from_it() {
    let (mut env, store) = leaving_for_the_copy();

    assert!(env.runner.run_tagged(OPEN));
    assert!(env.runner.run_tagged(SAVE));
    settle(&mut env);

    assert_eq!(store.opens(), ["a.jpg", "b.jpg", "b.jpg"]);
    assert_eq!(exposure(&env), Some(10));
    assert_eq!(shown_exposure(&env), Some(10));
    assert_eq!(env.vm.status_text(), "Edit: Exposure +0.10");
    env.vm.edit_adjust(1, false);
    settle(&mut env);
    assert_eq!(store.saves(), [saved("a.jpg", 10), saved("b.jpg", 20)]);
}

#[test]
fn a_change_of_the_copy_that_is_not_saved_yet_outlives_the_save_of_the_original() {
    let (mut env, _) = leaving_for_the_copy();
    assert!(env.runner.run_tagged(OPEN));
    env.pump();
    env.vm.edit_adjust(-1, false);

    assert!(env.runner.run_tagged(SAVE));
    env.pump();

    assert_eq!(env.runner.count_of(OPEN), 0);
    assert_eq!(exposure(&env), Some(-10));
}

// ---- crop by keyboard (E7) --------------------------------------------------------------------------------------------

/// Edit mode with `param` chosen.
fn editing_at(param: EditParam) -> (MainEnv, Arc<FakeStore>) {
    let (mut env, store) = editing();
    for _ in 0..EditParam::ALL.len() {
        if env.vm.edit_param() == Some(param) {
            break;
        }
        env.vm.edit_select(1);
    }
    assert_eq!(env.vm.edit_param(), Some(param));
    (env, store)
}

fn shown_size(env: &MainEnv) -> (i32, i32) {
    (
        env.vm.presenter().current_original_width(),
        env.vm.presenter().current_original_height(),
    )
}

fn viewer_size(env: &MainEnv) -> (i32, i32) {
    let viewer = env.vm.viewer();
    let viewer = viewer.borrow();
    (viewer.source_pixel_width(), viewer.source_pixel_height())
}

#[test]
fn the_crop_keys_resize_what_the_viewer_and_the_photo_information_see_and_save_it() {
    let (mut env, store) = editing_at(EditParam::CropSize);
    let full = shown_size(&env);
    assert!(full.0 > 1 && full.1 > 1, "{full:?}");

    env.vm.edit_adjust(-1, true);
    env.vm.edit_adjust(-1, true);
    assert_eq!(env.vm.status_text(), "Edit: Crop size 80.0%");
    settle(&mut env);

    let cropped = EditLook {
        crop: env.vm.edit_recipe().and_then(|recipe| recipe.crop),
        ..EditLook::default()
    };
    let expected = cropped.size(full.0, full.1);
    assert_ne!(expected, full);
    assert_eq!(shown_size(&env), expected);
    assert_eq!(viewer_size(&env), expected);
    let info = env.vm.presenter().shown_photo_info().expect("photo info");
    assert_eq!((info.width, info.height), expected);
    let stored = lock(&store.recipes).get("a.jpg").cloned().expect("saved");
    assert_eq!(stored.crop.map(|crop| crop.size), Some(800));

    env.vm.edit_reset(false);
    settle(&mut env);
    assert_eq!(shown_size(&env), full);
    assert_eq!(viewer_size(&env), full);
}

#[test]
fn a_reset_of_all_values_removes_the_crop_and_a_reset_of_one_keeps_it() {
    let (mut env, _) = editing_at(EditParam::CropRatio);
    env.vm.edit_adjust(1, false);
    for _ in 0..EditParam::ALL.len() {
        env.vm.edit_select(-1);
    }
    env.vm.edit_adjust(1, false);

    env.vm.edit_reset(false);
    let recipe = env.vm.edit_recipe().expect("recipe");
    assert_eq!(recipe.exposure, 0);
    assert_eq!(
        recipe.crop.map(|crop| (crop.ratio_width, crop.ratio_height)),
        Some((1, 1))
    );

    env.vm.edit_reset(true);
    assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));
    settle(&mut env);
}

#[test]
fn lost_masks_are_dropped_only_after_a_yes_and_the_photo_is_then_edited() {
    let (mut env, store) = album();
    store.lost_locals.store(true, Ordering::SeqCst);
    env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    env.vm.toggle_edit_mode();
    settle(&mut env);

    assert!(!env.vm.is_edit_mode());
    assert!(store.lost_locals.load(Ordering::SeqCst), "nothing is dropped");
    assert_eq!(confirmations(&env).len(), 1);
    assert_eq!(confirmations(&env)[0].0, "Drop the local edits of this photo");

    env.dialog.confirm_answer.store(true, Ordering::SeqCst);
    env.vm.toggle_edit_mode();
    settle(&mut env);

    assert!(env.vm.is_edit_mode());
    assert_eq!(exposure(&env), Some(0));
    assert!(!store.lost_locals.load(Ordering::SeqCst));
}

#[test]
fn reset_in_the_classic_layout_keeps_the_masks() {
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::Linear {
            from: Point { x: 0, y: 0 },
            to: Point { x: 0, y: 50_000 },
        },
        range: None,
        tone: MaskTone {
            exposure: -50,
            ..MaskTone::default()
        },
    };
    let locals = Some(Arc::new(Locals {
        masks: vec![Arc::new(mask)],
        spots: Vec::new(),
        removals: Vec::new(),
    }));
    let (mut env, store) = album();
    let recipe = EditRecipe {
        exposure: 30,
        locals: locals.clone(),
        ..EditRecipe::default()
    };
    lock(&store.recipes).insert("a.jpg".to_owned(), recipe);
    env.vm.toggle_edit_mode();
    settle(&mut env);

    env.vm.edit_reset(true);
    settle(&mut env);

    let kept = EditRecipe {
        locals,
        ..EditRecipe::default()
    };
    assert_eq!(lock(&store.recipes).get("a.jpg").cloned(), Some(kept));
}

#[test]
fn a_move_in_the_classic_quick_edit_does_not_offer_the_file_undo_key() {
    let (mut env, _) = editing();

    env.vm.run_action(0);
    // The status of the next photo's recipe, once read, replaces the note.
    env.settle_holding("the move", &[OPEN], |_| false);

    assert!(env.vm.is_edit_mode());
    let line = env.vm.status_text();
    assert!(line.contains("Moved a.jpg to "), "{line}");
    assert!(!line.contains("Ctrl+Z"), "{line}");
}

#[test]
fn apply_previous_gives_the_values_of_the_other_photo_changed_last() {
    let (mut env, store, _) = editing_with_presets(|_, _| {});
    assert_eq!(env.vm.previous_edit_values(), None);
    env.vm.edit_adjust(1, false);
    // Only this photo has been changed.
    assert_eq!(env.vm.previous_edit_values(), None);
    env.vm.next();
    settle(&mut env);
    assert_eq!(env.vm.previous_edit_values(), Some(values(10, 0)));

    choose(&mut env, &EditAction::ApplyPreset(values(10, 0)));
    settle(&mut env);

    // "b.jpg" is the newest now, and it is the photo on screen: the one before it is offered.
    assert_eq!(env.vm.previous_edit_values(), Some(values(10, 0)));
    assert_eq!(
        lock(&store.recipes).get("b.jpg").cloned(),
        Some(EditRecipe {
            exposure: 10,
            ..EditRecipe::default()
        })
    );
}

#[test]
fn apply_previous_forgets_a_change_taken_back() {
    let (mut env, _, _) = editing_with_presets(|_, _| {});
    env.vm.edit_adjust(1, false);
    env.vm.edit_undo();
    env.vm.next();
    settle(&mut env);
    assert_eq!(env.vm.previous_edit_values(), None);

    // Esc of a drag on "b.jpg": nothing of it is offered on the next photo.
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    let epoch = env.vm.folder_load_epoch();
    env.vm.edit_drag(&photo, epoch, EditParam::Exposure, 40);
    env.vm.edit_drag_cancel();
    env.vm.next();
    settle(&mut env);
    assert_eq!(env.vm.previous_edit_values(), None);
}
