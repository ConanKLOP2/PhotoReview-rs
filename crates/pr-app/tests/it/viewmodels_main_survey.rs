//! The survey commands of `MainViewModel` (`docs/LIGHTROOM-PLAN.md`, C6). Rust-only, no C# counterpart.

use crate::support;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::coordinators::traits::IFolderLoadSink;
use pr_app::input::primitives::RectD;
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::feature_texts::{self, FeatureText};
use pr_app::viewmodels::compare_view::{CompareGesture, CompareRequest};
use pr_app::viewmodels::survey::MarkOutcome;
use pr_core::library::meta::{ExifMeta, XmpMeta};
use pr_core::library::view::Filter;
use pr_core::metadata::{LabelNames, Rating, Replaced, XmpChange};
use pr_core::model::{LoadingMode, RawPairMode};
use support::main_env::{EnvOptions, MainEnv, update_settings};
use support::preview_fakes::lock;

const NAMES: [&str; 4] = ["a.jpg", "b.jpg", "c.jpg", "d.jpg"];

/// A folder `album` holding `names`, opened.
fn album(names: &[&str]) -> (MainEnv, Vec<String>) {
    let mut env = MainEnv::new();
    let (folder, files) = env.images("album", names);
    env.open(&folder);
    (env, files)
}

fn open_survey(env: &mut MainEnv) {
    env.vm.open_survey();
    env.settle();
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

/// Marks the photo at `index`, then goes back to the first one.
fn mark(env: &mut MainEnv, index: usize) {
    env.vm.first();
    env.settle();
    for _ in 0..index {
        env.vm.next();
        env.settle();
    }
    assert_eq!(env.vm.toggle_survey_mark(), MarkOutcome::Marked);
    env.vm.first();
    env.settle();
}

#[test]
fn open_without_marks_shows_the_current_photo_and_the_next_ones() {
    let (mut env, _) = album(&["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"]);
    env.vm.next();
    env.settle();

    open_survey(&mut env);

    assert!(env.vm.multi_view_visible());
    assert_eq!(cell_names(&env), ["b.jpg", "c.jpg", "d.jpg", "e.jpg"]);
    assert_eq!(selected_name(&env).as_deref(), Some("b.jpg"));
    assert!(env.vm.survey().cells().iter().all(|cell| cell.image().is_some()));
    assert!(env.vm.current_image().is_none());
    assert!(!env.vm.compare().is_visible());
}

#[test]
fn open_from_marks_selects_the_first_mark_when_the_current_photo_has_none() {
    let (mut env, _) = album(&NAMES);
    mark(&mut env, 3);
    mark(&mut env, 1);

    open_survey(&mut env);

    assert_eq!(cell_names(&env), ["b.jpg", "d.jpg"]);
    assert_eq!(selected_name(&env).as_deref(), Some("b.jpg"));
    assert_eq!(env.vm.current_index(), 1);
    assert_eq!(env.vm.toggle_survey_mark(), MarkOutcome::Refused);
}

#[test]
fn step_stops_at_both_ends() {
    let (mut env, _) = album(&NAMES);
    open_survey(&mut env);

    assert!(env.vm.survey_step(-1).is_empty());
    env.vm.survey_step(10);
    assert_eq!(env.vm.current_index(), 3);
    assert!(env.vm.survey_step(1).is_empty());
    env.vm.survey_step(-1);
    assert_eq!(selected_name(&env).as_deref(), Some("c.jpg"));
    env.vm.survey_step(i32::MIN);
    assert_eq!(env.vm.current_index(), 0);
    assert!(env.vm.survey_select(9).is_empty());
}

#[test]
fn close_leaves_on_the_selected_photo() {
    let (mut env, _) = album(&NAMES);
    open_survey(&mut env);
    env.vm.survey_select(2);

    env.vm.close_survey();
    env.settle();

    assert!(!env.vm.multi_view_visible());
    assert_eq!(env.vm.current_index(), 2);
    assert!(env.vm.current_image().is_some());
    assert_eq!(
        env.vm
            .presenter()
            .current_presented_path()
            .map(MainEnv::leaf)
            .as_deref(),
        Some("c.jpg")
    );
    assert!(env.vm.close_survey().is_empty());
}

#[test]
fn dropping_to_one_cell_closes_on_it_and_changes_no_file() {
    let (mut env, files) = album(&NAMES);
    mark(&mut env, 0);
    mark(&mut env, 2);
    open_survey(&mut env);

    env.vm.survey_drop();
    env.settle();

    assert!(!env.vm.survey().is_open());
    assert_eq!(env.vm.current_index(), 2);
    assert!(env.vm.current_image().is_some());
    let marked: Vec<String> = env
        .vm
        .survey_marks()
        .paths()
        .iter()
        .map(|path| MainEnv::leaf(path))
        .collect();
    assert_eq!(marked, ["c.jpg"]);
    assert_eq!(env.names(), NAMES);
    assert!(files.iter().all(|file| Path::new(file).exists()));
}

#[test]
fn fewer_than_two_photos_open_nothing() {
    let (mut env, _) = album(&["a.jpg"]);

    assert!(env.vm.open_survey().is_empty());

    assert!(!env.vm.survey().is_open());
    assert!(env.vm.survey_drop().is_empty());
    assert!(env.vm.survey_step(1).is_empty());
}

#[test]
fn a_fifth_mark_is_refused() {
    let (mut env, _) = album(&["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"]);
    for index in 0..4 {
        mark(&mut env, index);
    }
    env.vm.last();
    env.settle();

    assert_eq!(env.vm.toggle_survey_mark(), MarkOutcome::Full);
    assert_eq!(env.vm.survey_marks().paths().len(), 4);
}

#[test]
fn opening_another_folder_closes_the_survey_and_forgets_the_marks() {
    let (mut env, _) = album(&NAMES);
    mark(&mut env, 1);
    open_survey(&mut env);
    let (other, _) = env.images("other", &["x.jpg", "y.jpg"]);

    env.open(&other);

    assert!(!env.vm.survey().is_open());
    assert!(env.vm.survey_marks().paths().is_empty());
    assert_eq!(env.names(), ["x.jpg", "y.jpg"]);
    assert!(env.vm.current_image().is_some());
}

#[test]
fn next_ends_the_survey() {
    let (mut env, _) = album(&NAMES);
    open_survey(&mut env);
    env.vm.survey_select(1);

    env.vm.next();
    env.settle();

    assert!(!env.vm.survey().is_open());
    assert_eq!(env.vm.current_index(), 2);
    assert!(env.vm.current_image().is_some());
}

#[test]
fn toggle_compare_in_a_survey_closes_it() {
    let (mut env, _) = album(&NAMES);
    open_survey(&mut env);
    env.vm.survey_select(3);

    env.vm.toggle_compare();
    env.settle();

    assert!(!env.vm.multi_view_visible());
    assert!(!env.vm.compare().is_visible());
    assert_eq!(env.vm.current_index(), 3);
}

#[test]
fn a_compare_gesture_does_nothing_in_a_survey() {
    let (mut env, _) = album(&NAMES);
    open_survey(&mut env);
    let content = RectD {
        x: 0.0,
        y: 0.0,
        width: 400.0,
        height: 400.0,
    };

    let done = env.vm.compare_gesture(&CompareRequest {
        contents: [content, content],
        dpi_scale: 1.0,
        gesture: CompareGesture::ZoomIn,
        acting: None,
        anchor: None,
    });

    assert!(!done);
    assert!(env.vm.compare_layout_changed([content, content], 1.0).is_empty());
}

#[test]
fn a_settings_re_present_from_a_survey_does_not_force_the_capture_pair_open() {
    let mut env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        ..EnvOptions::default()
    });
    let (folder, _) = env.images("pairs", &["a.jpg", "a.cr2", "b.jpg", "b.cr2"]);
    env.open(&folder);
    open_survey(&mut env);
    assert!(env.vm.survey().is_open());
    let store = Arc::clone(&env.store);
    env.dialog.on_settings(move |_target| {
        update_settings(&store, |settings| settings.loading_mode = Some(LoadingMode::Original));
        true
    });

    env.vm.show_settings();
    env.settle();

    assert!(!env.vm.survey().is_open());
    assert!(!env.vm.compare().is_visible());
    assert!(env.vm.current_image().is_some());
}

/// Records which photo each rating went to.
#[derive(Default)]
struct Targets(Mutex<Vec<String>>);

impl MetadataWriter for Targets {
    fn write(
        &self,
        photo: &str,
        _change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        lock(&self.0).push(MainEnv::leaf(photo));
        Ok(Replaced::Nothing)
    }
}

#[test]
fn a_rating_goes_to_the_selected_cell() {
    let mut env = MainEnv::new();
    let writer = Arc::new(Targets::default());
    env.vm.set_metadata_writer(writer.clone(), true);
    let (folder, _) = env.images("album", &NAMES);
    env.open(&folder);
    open_survey(&mut env);
    env.vm.survey_select(1);
    let stars = Rating::new(5).unwrap_or_else(|| panic!("rating"));

    env.vm.apply_metadata(XmpChange::Rating(stars), false);
    env.settle();

    assert_eq!(*lock(&writer.0), ["b.jpg"]);
    assert!(env.vm.survey().is_open());
}

#[test]
fn a_mark_follows_its_photo_through_a_rename() {
    let (mut env, _) = album(&NAMES);
    mark(&mut env, 0);
    mark(&mut env, 2);

    env.vm.rename_current("e");
    env.settle();
    open_survey(&mut env);

    let mut cells = cell_names(&env);
    cells.sort();
    assert_eq!(cells, ["c.jpg", "e.jpg"]);
}

/// The probe's removal of `files[gone]`, none of them the current photo.
fn lose(env: &mut MainEnv, files: &[String], gone: &[usize]) {
    let removed: Vec<String> = gone.iter().map(|&index| files[index].clone()).collect();
    env.vm.catalog_mut_for_tests().remove_paths(&removed);
    env.vm
        .replay_sink_calls_for_tests(|sink| sink.on_unreadable_removed(&removed, false));
    env.settle();
}

#[test]
fn an_unreadable_file_loses_its_cell() {
    let (mut env, files) = album(&NAMES);
    open_survey(&mut env);
    env.vm.survey_select(2);

    lose(&mut env, &files, &[1]);

    assert!(env.vm.survey().is_open());
    assert_eq!(cell_names(&env), ["a.jpg", "c.jpg", "d.jpg"]);
    assert_eq!(selected_name(&env).as_deref(), Some("c.jpg"));
    assert_eq!(env.vm.current_index(), 1);
}

#[test]
fn losing_all_but_the_selected_cell_closes_the_survey_on_it() {
    let (mut env, files) = album(&NAMES);
    open_survey(&mut env);
    env.vm.survey_select(3);

    lose(&mut env, &files, &[0, 1, 2]);

    assert!(!env.vm.survey().is_open());
    assert_eq!(env.vm.current_index(), 0);
    assert!(env.vm.current_image().is_some());
}

#[test]
fn losing_the_selected_cell_alone_ends_the_survey_on_the_current_photo() {
    let (mut env, files) = album(&NAMES);
    open_survey(&mut env);
    env.vm.survey_select(1);
    // The catalog's current photo stays another one, as when only one member of a capture is lost.
    env.vm.catalog_mut_for_tests().set_current(2);

    lose(&mut env, &files, &[1]);

    assert!(!env.vm.survey().is_open());
    assert_eq!(env.vm.current_index(), 1);
    assert_eq!(
        env.vm
            .presenter()
            .current_presented_path()
            .map(MainEnv::leaf)
            .as_deref(),
        Some("c.jpg")
    );
}

/// A survey of the four photos with rating on; the writer records the targets.
fn rated_survey() -> (MainEnv, Arc<Targets>) {
    let mut env = MainEnv::new();
    let writer = Arc::new(Targets::default());
    env.vm.set_metadata_writer(writer.clone(), true);
    let (folder, _) = env.images("album", &NAMES);
    env.open(&folder);
    open_survey(&mut env);
    (env, writer)
}

fn five_stars_and_on() -> ReviewCommand {
    Rating::new(5)
        .and_then(|stars| ReviewCommand::metadata(&XmpChange::Rating(stars), true))
        .unwrap_or_else(|| panic!("rating command"))
}

#[test]
fn shift_rating_writes_the_cell_then_selects_the_next_one_and_keeps_the_survey() {
    let (mut env, writer) = rated_survey();

    env.vm.apply_metadata_command(five_stars_and_on());
    env.settle();

    assert_eq!(*lock(&writer.0), ["a.jpg"]);
    assert!(env.vm.survey().is_open());
    assert_eq!(selected_name(&env).as_deref(), Some("b.jpg"));
}

#[test]
fn shift_rating_on_the_last_cell_stays_there() {
    let (mut env, writer) = rated_survey();
    env.vm.survey_select(3);

    env.vm.apply_metadata_command(five_stars_and_on());
    env.settle();

    assert_eq!(*lock(&writer.0), ["d.jpg"]);
    assert!(env.vm.survey().is_open());
    assert_eq!(selected_name(&env).as_deref(), Some("d.jpg"));
}

#[test]
fn toggle_survey_opens_and_then_closes_on_the_selected_cell() {
    let (mut env, _) = album(&NAMES);

    env.vm.toggle_survey();
    env.settle();
    assert_eq!(cell_names(&env), NAMES);
    env.vm.survey_select(2);
    env.vm.toggle_survey();
    env.settle();

    assert!(!env.vm.survey().is_open());
    assert_eq!(env.vm.current_index(), 2);
    assert!(env.vm.current_image().is_some());
}

#[test]
fn toggle_survey_on_the_last_photo_says_that_two_photos_are_needed() {
    let (mut env, _) = album(&NAMES);
    env.vm.last();
    env.settle();

    env.vm.toggle_survey();

    assert!(!env.vm.survey().is_open());
    assert_eq!(
        env.vm.status_text(),
        feature_texts::english(FeatureText::SurveyNeedsTwo { mark_key: true })
    );
}

#[test]
fn the_two_photo_sentence_drops_the_mark_key_when_s_is_bound() {
    let (mut env, _) = album(&NAMES);
    let mut settings = (*env.vm.settings()).clone();
    settings.shortcuts.compare = "S".to_owned();
    env.vm.set_settings(Arc::new(settings));
    env.vm.last();
    env.settle();

    env.vm.toggle_survey();

    assert_eq!(
        env.vm.status_text(),
        feature_texts::english(FeatureText::SurveyNeedsTwo { mark_key: false })
    );
}

#[test]
fn mark_for_survey_reports_marked_unmarked_and_full() {
    let (mut env, _) = album(&["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"]);
    for count in 1..=4 {
        env.vm.mark_for_survey();
        assert_eq!(
            env.vm.status_text(),
            feature_texts::english(FeatureText::SurveyMarked { count })
        );
        env.vm.next();
        env.settle();
    }

    env.vm.mark_for_survey();
    assert_eq!(
        env.vm.status_text(),
        feature_texts::english(FeatureText::SurveyMarksFull)
    );
    env.vm.first();
    env.settle();
    env.vm.mark_for_survey();
    assert_eq!(
        env.vm.status_text(),
        feature_texts::english(FeatureText::SurveyUnmarked { count: 3 })
    );
    assert_eq!(env.vm.survey_marks().paths().len(), 3);
}

#[test]
fn the_mark_status_follows_the_ui_language() {
    let mut env = MainEnv::with_options(EnvOptions {
        vietnamese: true,
        ..EnvOptions::default()
    });
    let (folder, _) = env.images("album", &NAMES);
    env.open(&folder);

    env.vm.mark_for_survey();

    assert_eq!(
        env.vm.status_text(),
        feature_texts::vietnamese(FeatureText::SurveyMarked { count: 1 })
    );
}

#[test]
fn a_recycled_photo_is_not_counted_among_the_marks() {
    let (mut env, _) = album(&NAMES);
    env.vm.mark_for_survey();
    env.vm.recycle();
    env.settle();
    assert_eq!(env.names(), ["b.jpg", "c.jpg", "d.jpg"]);

    env.vm.mark_for_survey();
    assert_eq!(
        env.vm.status_text(),
        feature_texts::english(FeatureText::SurveyMarked { count: 1 })
    );
    env.vm.mark_for_survey();
    assert_eq!(
        env.vm.status_text(),
        feature_texts::english(FeatureText::SurveyUnmarked { count: 0 })
    );
}

#[test]
fn an_undo_brings_the_mark_back_into_the_count() {
    let (mut env, _) = album(&NAMES);
    env.vm.mark_for_survey();
    env.vm.recycle();
    env.settle();
    env.vm.undo();
    env.settle();
    assert_eq!(env.names(), NAMES);

    env.vm.last();
    env.settle();
    env.vm.mark_for_survey();

    assert_eq!(
        env.vm.status_text(),
        feature_texts::english(FeatureText::SurveyMarked { count: 2 })
    );
}

/// The camera of a photo is its file name, so a camera filter picks the photos to show.
struct NameAsCamera;

impl MetadataSource for NameAsCamera {
    fn exif(&self, photo: &str) -> Option<ExifMeta> {
        Some(ExifMeta {
            camera: Some(MainEnv::leaf(photo)),
            ..ExifMeta::default()
        })
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, _photo: &str, _names: &LabelNames) -> XmpMeta {
        XmpMeta::default()
    }
}

impl PreloadGate for NameAsCamera {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

#[test]
fn a_filtered_out_mark_counts_and_the_mark_of_a_removed_photo_does_not() {
    let (mut env, _) = album(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
    env.vm
        .set_metadata_index(Arc::new(NameAsCamera), Arc::new(NameAsCamera));
    mark(&mut env, 0);
    mark(&mut env, 1);
    env.vm.apply_library_view(
        Filter {
            cameras: ["b.jpg", "c.jpg", "d.jpg"].map(str::to_owned).to_vec(),
            ..Filter::default()
        },
        None,
    );
    env.settle();
    assert_eq!(env.vm.catalog().hidden_count(), 1);

    env.vm.last();
    env.settle();
    env.vm.mark_for_survey();
    assert_eq!(
        env.vm.status_text(),
        feature_texts::english(FeatureText::SurveyMarked { count: 3 })
    );

    env.vm.clear_library_view();
    env.settle();
    env.vm.first();
    env.settle();
    env.vm.recycle(); // a.jpg
    env.settle();
    env.vm.last();
    env.settle();
    env.vm.mark_for_survey();
    assert_eq!(
        env.vm.status_text(),
        feature_texts::english(FeatureText::SurveyUnmarked { count: 1 })
    );
}
