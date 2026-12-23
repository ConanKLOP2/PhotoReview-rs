//! The survey view of the presenter (`docs/LIGHTROOM-PLAN.md`, C6): sequential preview loads, selection, lifetime and
//! late results. Rust-only, no C# counterpart. The preview jobs queue in a [`ManualRunner`] and run only when the test
//! says so.

use crate::support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use pr_app::coordinators::presenter::state::{ImagePresenter, PresenterChanges, PresenterEnv};
use pr_core::file_actions::rename::PathKeyMap;
use support::main_env::ManualRunner;
use support::present_helpers::{images_shown, presented_paths, start};
use support::presenter_fakes::{FixtureOptions, PresenterFixture};
use support::preview_fakes::{SizedDecoder, TIMEOUT};

const SURVEY: &str = "PhotoReviewRs.SurveyPreview";
const NAMES: [&str; 4] = ["a.jpg", "b.jpg", "c.jpg", "d.jpg"];

fn fixture() -> (PresenterFixture, Arc<ManualRunner>) {
    let runner = ManualRunner::new();
    let options = FixtureOptions {
        runner: Some(runner.clone()),
        ..FixtureOptions::default()
    };
    (
        PresenterFixture::with_options(SizedDecoder::new(), &NAMES, options),
        runner,
    )
}

fn with_env<R>(f: &mut PresenterFixture, run: impl FnOnce(&mut ImagePresenter, &mut PresenterEnv<'_>) -> R) -> R {
    let mut env = PresenterEnv {
        catalog: &mut f.catalog,
        settings: &f.settings,
        session: f.session.as_mut(),
        format: f.format.ctx(),
    };
    run(&mut f.presenter, &mut env)
}

/// Opens a survey of `names` with `names[selected]` selected.
fn open(f: &mut PresenterFixture, names: &[&str], selected: usize) -> PresenterChanges {
    let paths: Vec<String> = names.iter().map(|name| f.path(name)).collect();
    let selected = paths[selected].clone();
    with_env(f, |presenter, env| presenter.open_survey(env, paths, &selected))
}

/// Runs the oldest queued survey load and applies its result.
fn load_one(f: &mut PresenterFixture, runner: &ManualRunner) -> PresenterChanges {
    assert!(runner.run_tagged(SURVEY), "no survey load is queued");
    f.pump()
}

/// Which cells hold an image.
fn loaded(f: &PresenterFixture) -> Vec<bool> {
    f.presenter
        .survey()
        .cells()
        .iter()
        .map(|cell| cell.image().is_some())
        .collect()
}

/// Lets a present end while the queued survey loads stay queued.
fn finish_present(f: &mut PresenterFixture, runner: &ManualRunner) {
    let deadline = Instant::now() + TIMEOUT;
    while !f.presenter.is_idle() {
        assert!(Instant::now() < deadline, "the present did not end");
        while let Some(at) = runner.position_not_in(&[SURVEY]) {
            runner.run_at(at);
        }
        f.presenter.wait_for_event(Duration::from_millis(20));
        f.pump();
    }
}

#[test]
fn open_queues_one_load_at_a_time_the_selected_cell_first() {
    let (mut f, runner) = fixture();

    let changes = open(&mut f, &NAMES[..3], 1);

    assert!(changes.contains(PresenterChanges::SURVEY));
    assert!(f.presenter.multi_view_visible());
    assert_eq!(f.presenter.multi_selected_path(), Some(f.path("b.jpg").as_str()));
    assert_eq!(f.catalog.current_index(), 1);
    assert_eq!(runner.count_of(SURVEY), 1);
    assert!(!f.presenter.is_idle());

    assert!(load_one(&mut f, &runner).contains(PresenterChanges::SURVEY));
    assert_eq!(loaded(&f), [false, true, false]);
    load_one(&mut f, &runner);
    assert_eq!(loaded(&f), [true, true, false]);
    load_one(&mut f, &runner);
    assert_eq!(loaded(&f), [true, true, true]);

    assert_eq!(runner.count_of(SURVEY), 0);
    assert!(f.presenter.is_idle());
    assert_eq!(images_shown(&f), 0, "the single view stays empty");
    assert!(presented_paths(&f).is_empty());
}

#[test]
fn select_changes_the_current_photo_and_what_loads_next() {
    let (mut f, runner) = fixture();
    open(&mut f, &NAMES, 0);

    let changes = with_env(&mut f, |presenter, env| presenter.survey_select(env, 2));

    assert!(changes.contains(PresenterChanges::SURVEY | PresenterChanges::CURRENT_PATH));
    assert_eq!(f.catalog.current_index(), 2);
    assert_eq!(f.presenter.current_presented_path(), Some(f.path("c.jpg").as_str()));
    assert_eq!(runner.count_of(SURVEY), 1, "the running load goes on");
    load_one(&mut f, &runner);
    load_one(&mut f, &runner);
    assert_eq!(loaded(&f), [true, false, true, false]);
    let unchanged = with_env(&mut f, |presenter, env| presenter.survey_select(env, 2));
    assert!(unchanged.is_empty());
}

#[test]
fn the_late_result_of_a_dropped_cell_is_ignored() {
    let (mut f, runner) = fixture();
    open(&mut f, &NAMES[..3], 0);

    let (dropped, _) = with_env(&mut f, |presenter, env| presenter.survey_drop_selected(env));

    assert_eq!(dropped, Some(f.path("a.jpg")));
    assert_eq!(f.catalog.current_index(), 1);
    assert_eq!(f.catalog.count(), 4, "nothing leaves the catalog");
    assert_eq!(runner.count_of(SURVEY), 1, "still the load of the dropped cell");
    load_one(&mut f, &runner);
    assert_eq!(loaded(&f), [false, false]);
    load_one(&mut f, &runner);
    assert_eq!(loaded(&f), [true, false]);
}

#[test]
fn a_present_ends_the_survey_and_its_late_load_is_ignored() {
    let (mut f, runner) = fixture();
    open(&mut f, &NAMES[..2], 0);

    start(&mut f, 2);
    assert!(!f.presenter.survey().is_open());
    finish_present(&mut f, &runner);
    let shown = images_shown(&f);
    assert!(f.presenter.current_image().is_some());

    let changes = load_one(&mut f, &runner);

    assert!(changes.is_empty());
    assert!(f.presenter.survey().cells().is_empty());
    assert_eq!(images_shown(&f), shown);
    assert_eq!(runner.count_of(SURVEY), 0);
}

#[test]
fn the_result_of_the_previous_survey_is_ignored_after_a_reopen() {
    let (mut f, runner) = fixture();
    open(&mut f, &NAMES[..2], 0);
    open(&mut f, &NAMES[..2], 0);
    assert_eq!(runner.count_of(SURVEY), 2);

    load_one(&mut f, &runner);
    assert_eq!(loaded(&f), [false, false]);
    assert!(!f.presenter.survey().cells()[0].failed());
    assert!(!f.presenter.is_idle());

    load_one(&mut f, &runner);
    assert_eq!(loaded(&f), [true, false]);
}

#[test]
fn clear_presentation_ends_the_survey_and_queues_nothing_more() {
    let (mut f, runner) = fixture();
    open(&mut f, &NAMES[..3], 0);

    let changes = with_env(&mut f, |presenter, env| presenter.clear_presentation(env));

    assert!(changes.contains(PresenterChanges::SURVEY));
    assert!(!f.presenter.multi_view_visible());
    assert!(f.presenter.is_idle());
    load_one(&mut f, &runner);
    assert_eq!(runner.count_of(SURVEY), 0);
}

#[test]
fn open_supersedes_a_present_in_flight() {
    let (mut f, runner) = fixture();
    start(&mut f, 0);

    open(&mut f, &NAMES[..2], 1);
    f.pump_until(|f| !f.presenter.is_present_in_flight());
    load_one(&mut f, &runner);
    load_one(&mut f, &runner);

    assert_eq!(loaded(&f), [true, true]);
    assert!(f.presenter.current_image().is_none());
    assert_eq!(images_shown(&f), 0);
    assert!(presented_paths(&f).is_empty());
}

#[test]
fn a_vanished_file_fails_its_cell_and_the_next_one_loads() {
    let (mut f, runner) = fixture();
    open(&mut f, &NAMES[..2], 0);
    std::fs::remove_file(f.path("a.jpg")).unwrap_or_else(|error| panic!("remove: {error}"));

    load_one(&mut f, &runner);

    assert!(f.presenter.survey().cells()[0].failed());
    assert!(f.presenter.status_is_error());
    assert!(f.presenter.status_text().contains("a.jpg"));
    assert_eq!(f.catalog.count(), 4);
    load_one(&mut f, &runner);
    assert_eq!(loaded(&f), [false, true]);
    assert_eq!(runner.count_of(SURVEY), 0, "a failed cell is not tried again");
    assert!(f.presenter.is_idle());
}

#[test]
fn open_refuses_bad_paths_without_any_change() {
    let (mut f, runner) = fixture();
    start(&mut f, 0);
    finish_present(&mut f, &runner);
    let shown = images_shown(&f);
    let (a, b, unknown) = (f.path("a.jpg"), f.path("b.jpg"), f.path("unknown.jpg"));
    let five: Vec<String> = ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "a.jpg"]
        .iter()
        .map(|name| f.path(name))
        .collect();

    for (paths, selected) in [
        (vec![a.clone()], a.clone()),
        (five, a.clone()),
        (vec![a.clone(), unknown.clone()], a.clone()),
        (vec![a.clone(), b.clone()], unknown.clone()),
    ] {
        let changes = with_env(&mut f, |presenter, env| presenter.open_survey(env, paths, &selected));
        assert!(changes.is_empty());
    }

    assert!(!f.presenter.survey().is_open());
    assert!(f.presenter.current_image().is_some());
    assert_eq!(images_shown(&f), shown);
    assert_eq!(runner.count_of(SURVEY), 0);
}

#[test]
fn open_stops_the_preload_and_starts_none_beside_its_own_reads() {
    let (mut f, runner) = fixture();
    let before = f.preload.total_calls();

    open(&mut f, &NAMES, 0);
    for _ in 0..NAMES.len() {
        load_one(&mut f, &runner);
    }

    assert_eq!(f.preload.total_calls(), before + 1, "the one call is the cancel");
    assert!(f.preload.notified().is_empty());
    assert!(f.preload.preload_around_calls().is_empty());
}

#[test]
fn an_acted_cell_goes_and_its_load_is_replaced_by_the_selected_one() {
    let (mut f, runner) = fixture();
    open(&mut f, &NAMES[..3], 0);
    let gone = f.path("a.jpg");
    f.catalog.remove(&gone);

    let changes = with_env(&mut f, |presenter, env| presenter.survey_remove_acted(env));

    assert!(changes.contains(PresenterChanges::SURVEY | PresenterChanges::CURRENT_PATH));
    assert_eq!(f.presenter.multi_selected_path(), Some(f.path("b.jpg").as_str()));
    assert_eq!(f.catalog.current_index(), 0);
    assert_eq!(runner.count_of(SURVEY), 2, "the cancelled load and the new one");
    load_one(&mut f, &runner);
    assert_eq!(loaded(&f), [false, false], "the late result is ignored");
    assert!(!f.presenter.is_idle());
    load_one(&mut f, &runner);
    assert_eq!(loaded(&f), [true, false]);
}

#[test]
fn survey_remove_acted_does_nothing_without_a_survey() {
    let (mut f, runner) = fixture();

    let changes = with_env(&mut f, |presenter, env| presenter.survey_remove_acted(env));

    assert!(changes.is_empty());
    assert_eq!(runner.count_of(SURVEY), 0);
}

#[test]
fn every_open_survey_has_its_own_id() {
    let (mut f, _runner) = fixture();
    assert_eq!(f.presenter.survey_id(), None);
    open(&mut f, &NAMES[..2], 0);
    let first = f.presenter.survey_id();
    open(&mut f, &NAMES[..2], 0);

    assert!(first.is_some());
    assert!(f.presenter.survey_id().is_some());
    assert_ne!(f.presenter.survey_id(), first);
}

#[test]
fn a_rename_ends_the_survey_even_when_no_name_changed() {
    let (mut f, _runner) = fixture();
    open(&mut f, &NAMES[..2], 0);

    let format = f.format.ctx();
    let (kept, changes) = f.presenter.retarget_path(&PathKeyMap::new(), &format);

    assert!(!kept, "the caller must present again");
    assert!(changes.contains(PresenterChanges::SURVEY));
    assert!(!f.presenter.survey().is_open());
    assert_eq!(f.presenter.survey_id(), None);
}
