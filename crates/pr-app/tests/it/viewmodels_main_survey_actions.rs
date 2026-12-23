//! File actions and lifetime in the survey (`docs/LIGHTROOM-PLAN.md`, C7). Rust-only, no C# counterpart. Every file is
//! under the test root; "recycling" moves it into another folder of that root.

use crate::support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::localization::feature_texts::{self, FeatureText};
use pr_core::metadata::{Rating, Replaced, XmpChange};
use pr_core::model::RawPairMode;
use pr_imaging::decode_types::{DecodeRequest, DecodedImageView, ImageInfo};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::{Gate, SizedDecoder, lock};

const NAMES: [&str; 4] = ["a.jpg", "b.jpg", "c.jpg", "d.jpg"];
/// The action profiles of `default_actions`.
const MOVE: i32 = 0;
const COPY: i32 = 1;

/// A folder `album` holding `names`, opened, with its survey open (the first photo selected).
fn survey_in(env: &mut MainEnv, names: &[&str]) -> (String, Vec<String>) {
    let (folder, files) = env.images("album", names);
    env.open(&folder);
    env.vm.open_survey();
    env.settle();
    assert!(env.vm.survey().is_open());
    (folder, files)
}

fn survey_of(names: &[&str]) -> (MainEnv, String, Vec<String>) {
    let mut env = MainEnv::new();
    let (folder, files) = survey_in(&mut env, names);
    (env, folder, files)
}

fn cell_names(env: &MainEnv) -> Vec<String> {
    env.vm
        .survey()
        .cells()
        .iter()
        .map(|cell| MainEnv::leaf(cell.path()))
        .collect()
}

fn selected_name(env: &MainEnv) -> Option<String> {
    env.vm.multi_selected_path().map(MainEnv::leaf)
}

fn presented_name(env: &MainEnv) -> Option<String> {
    env.vm.presenter().current_presented_path().map(MainEnv::leaf)
}

/// Settles everything except the file operation.
fn in_flight(env: &mut MainEnv) {
    env.settle_holding("everything but the file operation", &["FileAction"], |_| false);
}

/// Holds the gate with a Copy of the first cell, then selects the cell `index`: commands pressed now wait.
fn busy_on_the_first_cell(env: &mut MainEnv, index: usize) {
    env.vm.run_action(COPY);
    in_flight(env);
    env.vm.survey_select(index);
    assert!(env.vm.is_file_action_in_progress());
}

fn sorted(folder: &str, name: &str) -> PathBuf {
    Path::new(folder).join("Sorted").join(name)
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

fn assert_refused(env: &MainEnv) {
    assert_eq!(env.vm.status_text(), feature_texts::english(FeatureText::ActionNotRun));
    assert!(!env.vm.is_file_action_in_progress());
}

#[test]
fn recycle_removes_the_cell_before_the_file_operation() {
    let (mut env, _, files) = survey_of(&NAMES);
    env.vm.survey_select(1);

    env.vm.recycle();
    in_flight(&mut env);

    assert!(env.vm.survey().is_open());
    assert_eq!(cell_names(&env), ["a.jpg", "c.jpg", "d.jpg"]);
    assert_eq!(selected_name(&env).as_deref(), Some("c.jpg"));
    assert_eq!(env.vm.current_index(), 1);
    assert!(env.vm.current_image().is_none(), "the single view stays empty");
    assert!(exists(&files[1]), "the file operation has not run yet");

    env.settle();

    assert_eq!(env.bin.recycled(), [files[1].clone()]);
    assert_eq!(cell_names(&env), ["a.jpg", "c.jpg", "d.jpg"]);
    assert!(!env.vm.is_file_action_in_progress());
    assert!(env.vm.is_idle());
}

#[test]
fn moving_the_last_cell_selects_the_new_last_one() {
    let (mut env, folder, _) = survey_of(&NAMES);
    env.vm.survey_select(3);

    env.vm.run_action(MOVE);
    env.settle();

    assert!(sorted(&folder, "d.jpg").exists());
    assert_eq!(cell_names(&env), ["a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(selected_name(&env).as_deref(), Some("c.jpg"));
}

#[test]
fn a_move_from_two_cells_closes_on_the_other_photo() {
    let (mut env, folder, _) = survey_of(&["a.jpg", "b.jpg"]);

    env.vm.run_action(MOVE);
    in_flight(&mut env);

    assert!(!env.vm.survey().is_open());
    assert_eq!(presented_name(&env).as_deref(), Some("b.jpg"));
    assert!(env.vm.current_image().is_some());

    env.settle();

    assert!(sorted(&folder, "a.jpg").exists());
    assert_eq!(env.names(), ["b.jpg"]);
    assert!(env.vm.is_idle());
}

#[test]
fn copy_keeps_every_cell_and_the_selection() {
    let (mut env, folder, files) = survey_of(&NAMES);
    env.vm.survey_select(1);

    env.vm.run_action(COPY);
    env.settle();

    assert!(Path::new(&folder).join("Backup").join("b.jpg").exists());
    assert!(exists(&files[1]));
    assert_eq!(cell_names(&env), NAMES);
    assert_eq!(selected_name(&env).as_deref(), Some("b.jpg"));
}

#[test]
fn a_queued_command_keeps_its_cell_when_the_selection_moves() {
    let (mut env, _, files) = survey_of(&NAMES);
    busy_on_the_first_cell(&mut env, 1);
    env.vm.recycle();
    env.vm.survey_select(2);

    env.settle();

    assert_eq!(env.bin.recycled(), [files[1].clone()]);
    assert_eq!(cell_names(&env), ["a.jpg", "c.jpg", "d.jpg"]);
    assert_eq!(selected_name(&env).as_deref(), Some("c.jpg"));
}

#[test]
fn a_queued_command_on_a_dropped_cell_is_refused() {
    let (mut env, _, files) = survey_of(&NAMES);
    busy_on_the_first_cell(&mut env, 1);
    env.vm.recycle();
    env.vm.survey_drop();

    env.settle();

    assert!(env.bin.recycled().is_empty());
    assert!(files.iter().all(|file| exists(file)));
    assert_eq!(cell_names(&env), ["a.jpg", "c.jpg", "d.jpg"]);
    assert_refused(&env);
}

#[test]
fn a_second_press_on_the_same_cell_acts_once() {
    let (mut env, _, files) = survey_of(&NAMES);
    busy_on_the_first_cell(&mut env, 1);
    env.vm.recycle();
    env.vm.recycle();

    env.settle();

    assert_eq!(env.bin.recycled(), [files[1].clone()]);
    assert_eq!(cell_names(&env), ["a.jpg", "c.jpg", "d.jpg"]);
    assert_refused(&env);
}

#[test]
fn a_queued_command_is_refused_after_the_survey_closed() {
    let (mut env, _, files) = survey_of(&NAMES);
    busy_on_the_first_cell(&mut env, 1);
    env.vm.recycle();
    env.vm.close_survey();

    env.settle();

    assert!(env.bin.recycled().is_empty());
    assert!(files.iter().all(|file| exists(file)));
    assert_eq!(env.vm.current_index(), 1);
    assert_refused(&env);
}

#[test]
fn a_folder_change_drops_the_queued_survey_command() {
    let (mut env, _, files) = survey_of(&NAMES);
    let (other, others) = env.images("other", &["x.jpg", "y.jpg"]);
    busy_on_the_first_cell(&mut env, 1);
    env.vm.recycle();
    env.vm
        .open_folder(&other, None)
        .unwrap_or_else(|error| panic!("open: {error}"));

    env.settle();

    assert!(env.bin.recycled().is_empty());
    assert!(files.iter().chain(&others).all(|file| exists(file)));
    assert!(!env.vm.survey().is_open());
    assert!(!env.vm.is_file_action_in_progress());
}

/// Accepts every write.
struct Accepts;

impl MetadataWriter for Accepts {
    fn write(
        &self,
        _photo: &str,
        _change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        Ok(Replaced::Nothing)
    }
}

/// A survey with a Move of the second cell waiting for the rating write of that photo.
fn move_waiting_for_a_write() -> (MainEnv, String, Vec<String>) {
    let mut env = MainEnv::new();
    env.vm.set_metadata_writer(Arc::new(Accepts), true);
    let (folder, files) = survey_in(&mut env, &NAMES);
    env.vm.survey_select(1);
    let stars = Rating::new(5).unwrap_or_else(|| panic!("rating"));
    env.vm.apply_metadata(XmpChange::Rating(stars), false);
    env.vm.run_action(MOVE);
    assert!(env.vm.is_file_action_in_progress());
    assert_eq!(env.runner.count_of("FileAction"), 0, "the move waits for the write");
    (env, folder, files)
}

#[test]
fn a_command_waiting_for_a_rating_write_keeps_its_cell() {
    let (mut env, folder, files) = move_waiting_for_a_write();
    env.vm.survey_select(2);

    env.settle();

    assert!(sorted(&folder, "b.jpg").exists());
    assert!(exists(&files[2]));
    assert_eq!(cell_names(&env), ["a.jpg", "c.jpg", "d.jpg"]);
    assert_eq!(selected_name(&env).as_deref(), Some("c.jpg"));
}

#[test]
fn a_command_waiting_for_a_rating_write_is_refused_when_its_cell_is_dropped() {
    let (mut env, folder, files) = move_waiting_for_a_write();
    env.vm.survey_drop();

    env.settle();

    assert!(!sorted(&folder, "b.jpg").exists());
    assert!(files.iter().all(|file| exists(file)));
    assert_refused(&env);
}

#[test]
fn move_to_folder_acts_on_the_selected_cell() {
    let (mut env, _, files) = survey_of(&NAMES);
    let destination = env.folder("destination");
    env.vm.survey_select(1);

    env.vm.move_to_folder(true);
    env.settle();
    assert_eq!(cell_names(&env), NAMES, "a cancelled picker changes nothing");
    assert!(exists(&files[1]));

    *lock(&env.picker.answer) = Some(destination.clone());
    env.vm.move_to_folder(true);
    env.settle();

    assert!(Path::new(&destination).join("b.jpg").exists());
    assert!(!exists(&files[1]));
    assert_eq!(cell_names(&env), ["a.jpg", "c.jpg", "d.jpg"]);
    assert_eq!(selected_name(&env).as_deref(), Some("c.jpg"));
}

#[test]
fn a_capture_group_cell_asks_as_compare_does() {
    let mut env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        ..EnvOptions::default()
    });
    let (_, files) = survey_in(&mut env, &["a.jpg", "a.cr2", "b.jpg", "b.cr2", "c.jpg"]);
    env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    env.vm.recycle();
    env.settle();

    assert_eq!(lock(&env.dialog.confirmations).len(), 1);
    assert!(env.bin.recycled().is_empty());
    assert_eq!(cell_names(&env), ["a.jpg", "b.jpg", "c.jpg"]);

    env.dialog.confirm_answer.store(true, Ordering::SeqCst);
    env.vm.recycle();
    env.settle();

    assert_eq!(lock(&env.dialog.confirmations).len(), 2);
    assert!(!exists(&files[0]) && !exists(&files[1]));
    assert_eq!(env.bin.recycled().len(), 2);
    assert_eq!(cell_names(&env), ["b.jpg", "c.jpg"]);
}

#[test]
fn a_failed_move_restores_the_file_to_the_list_but_not_to_the_survey() {
    let mut env = MainEnv::with_options(EnvOptions {
        move_override: Some(Arc::new(|_: &Path, _: &Path| {
            Err(std::io::Error::other("Simulated disk error."))
        })),
        ..EnvOptions::default()
    });
    let (_, files) = survey_in(&mut env, &NAMES);
    env.vm.survey_select(1);

    env.vm.run_action(MOVE);
    env.settle();

    assert!(exists(&files[1]));
    assert_eq!(env.names(), NAMES);
    assert_eq!(cell_names(&env), ["a.jpg", "c.jpg", "d.jpg"]);
    assert_eq!(selected_name(&env).as_deref(), Some("c.jpg"));
    assert_eq!(env.vm.current_index(), 2);
    assert!(env.vm.status_text().contains("MoveToSub"), "{}", env.vm.status_text());
    assert!(!env.vm.is_file_action_in_progress());
}

#[test]
fn a_refused_recycle_keeps_every_cell() {
    let (mut env, _, files) = survey_of(&NAMES);
    env.bin.no_bin_for(&files[1]);
    env.vm.survey_select(1);

    env.vm.recycle();
    env.settle();

    assert!(exists(&files[1]));
    assert_eq!(cell_names(&env), NAMES);
    assert_eq!(selected_name(&env).as_deref(), Some("b.jpg"));
    assert_eq!(lock(&env.dialog.errors).len(), 1);
}

#[test]
fn undo_leaves_the_survey_and_restores_the_photo() {
    for recycle in [false, true] {
        let (mut env, _, files) = survey_of(&NAMES);
        env.vm.survey_select(1);
        if recycle {
            env.vm.recycle();
        } else {
            env.vm.run_action(MOVE);
        }
        env.settle();
        assert!(!exists(&files[1]));

        env.vm.undo();
        env.settle();

        assert!(!env.vm.survey().is_open(), "recycle={recycle}");
        assert!(exists(&files[1]), "recycle={recycle}");
        assert_eq!(env.names(), NAMES, "recycle={recycle}");
        assert!(env.vm.current_image().is_some(), "recycle={recycle}");
        assert!(env.vm.is_idle(), "recycle={recycle}");
    }
}

#[test]
fn a_rename_ends_the_survey_on_the_new_name() {
    let (mut env, _, _) = survey_of(&NAMES);
    env.vm.survey_select(1);

    env.vm.rename_current("bad:name");
    env.settle();
    assert!(env.vm.survey().is_open(), "a refused name changes nothing");
    assert_eq!(selected_name(&env).as_deref(), Some("b.jpg"));

    env.vm.rename_current("e");
    env.settle();

    assert!(!env.vm.survey().is_open());
    assert_eq!(presented_name(&env).as_deref(), Some("e.jpg"));
    assert!(env.vm.current_image().is_some());
    assert!(env.vm.is_idle());
}

/// Previews wait at the gate once `hold` is set.
#[derive(Debug)]
struct HeldPreviews {
    inner: Arc<SizedDecoder>,
    hold: AtomicBool,
    gate: Arc<Gate>,
}

impl ImageDecoder for HeldPreviews {
    fn decode(&self, request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        if self.hold.load(Ordering::SeqCst) {
            self.gate.wait();
        }
        self.inner.decode(request)
    }

    fn read_info(&self, path: &str) -> Result<ImageInfo, DecodeError> {
        self.inner.read_info(path)
    }
}

#[test]
fn an_action_does_not_wait_for_the_previews_to_load() {
    let decoder = Arc::new(HeldPreviews {
        inner: SizedDecoder::new(),
        hold: AtomicBool::new(false),
        gate: Gate::new(),
    });
    let mut env = MainEnv::with_options(EnvOptions {
        decoder: decoder.clone(),
        ..EnvOptions::default()
    });
    let (folder, _) = env.images("album", &NAMES);
    env.open(&folder);
    decoder.hold.store(true, Ordering::SeqCst);
    env.vm.open_survey();

    env.vm.run_action(MOVE);
    env.settle_holding("the move to finish", &[], |env| !env.vm.is_file_action_in_progress());

    assert!(sorted(&folder, "a.jpg").exists());
    assert_eq!(cell_names(&env), ["b.jpg", "c.jpg", "d.jpg"]);
    assert!(
        env.vm.survey().cells().iter().any(|cell| cell.image().is_none()),
        "the previews are still loading"
    );

    decoder.gate.open();
    env.settle();

    assert!(env.vm.survey().cells().iter().all(|cell| cell.image().is_some()));
}

#[test]
fn toggle_survey_while_a_file_action_runs_says_busy() {
    let mut env = MainEnv::new();
    let (folder, _) = env.images("album", &NAMES);
    env.open(&folder);
    env.vm.run_action(COPY);
    in_flight(&mut env);
    assert!(env.vm.is_file_action_in_progress());

    env.vm.toggle_survey();

    assert!(!env.vm.survey().is_open());
    assert_eq!(env.vm.status_text(), env.text("core.undo.busy"));
    env.settle();
}
