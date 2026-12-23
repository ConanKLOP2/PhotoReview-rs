//! The pure survey state (`docs/LIGHTROOM-PLAN.md`, C6): which photos a survey shows, the marks and the cells.
//! Rust-only, no C# counterpart.

use std::sync::Arc;

use pr_app::viewmodels::survey::{MarkOutcome, SurveyCell, SurveyMarks, SurveyViewModel, survey_paths};
use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::types::CatalogEntry;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::model::RawPairMode;
use pr_core::model::enums::DecoderBackend;
use pr_imaging::decode_types::{DecodedImage, DecodedImageOptions, PlatformImage};

const NAMES: [&str; 6] = [
    "C:\\p\\a.jpg",
    "C:\\p\\b.jpg",
    "C:\\p\\c.jpg",
    "C:\\p\\d.jpg",
    "C:\\p\\e.jpg",
    "C:\\p\\f.jpg",
];

fn catalog(current: i32) -> ReviewCatalog {
    let mut catalog = ReviewCatalog::new();
    let entries = NAMES
        .iter()
        .map(|path| CatalogEntry::new(*path).unwrap_or_else(|error| panic!("entry: {error:?}")))
        .collect();
    catalog.reset(entries, RawPairMode::Separate, None);
    assert!(catalog.set_current(current));
    catalog
}

fn marks(paths: &[&str]) -> SurveyMarks {
    let mut marks = SurveyMarks::default();
    for path in paths {
        assert_eq!(marks.toggle(path), MarkOutcome::Marked);
    }
    marks
}

fn image() -> Arc<DecodedImage> {
    let options = DecodedImageOptions {
        downscaled: true,
        orientation: 1,
        actual_backend: DecoderBackend::Wpf,
        original_width: 6000,
        original_height: 4000,
        exif: None,
        is_degraded_fallback: false,
    };
    let image = DecodedImage::new(PlatformImage::Opaque(Arc::new(0_u8)), 600, 400, 960_000, options)
        .unwrap_or_else(|error| panic!("test image: {error}"));
    Arc::new(image)
}

fn owned(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| (*path).to_owned()).collect()
}

#[test]
fn two_or_more_marks_are_shown_in_catalog_order() {
    let marks = marks(&[NAMES[4], NAMES[1], "c:\\P\\D.JPG"]);

    assert_eq!(
        survey_paths(&catalog(0), &marks, None),
        owned(&[NAMES[1], NAMES[3], NAMES[4]])
    );
}

#[test]
fn no_mark_or_one_mark_shows_the_current_photo_and_the_next_ones_up_to_four() {
    for marked in [&[][..], &[NAMES[5]][..]] {
        assert_eq!(
            survey_paths(&catalog(1), &marks(marked), None),
            owned(&[NAMES[1], NAMES[2], NAMES[3], NAMES[4]])
        );
    }
    assert_eq!(
        survey_paths(&catalog(4), &SurveyMarks::default(), None),
        owned(&[NAMES[4], NAMES[5]])
    );
}

#[test]
fn the_last_photo_alone_gives_no_survey() {
    assert!(survey_paths(&catalog(5), &SurveyMarks::default(), None).is_empty());
}

#[test]
fn marks_that_left_the_catalog_are_skipped() {
    let kept = marks(&[NAMES[3], "C:\\p\\gone.jpg", NAMES[0]]);
    assert_eq!(survey_paths(&catalog(2), &kept, None), owned(&[NAMES[0], NAMES[3]]));

    // Only one is left: current and next.
    let one = marks(&[NAMES[0], "C:\\p\\gone.jpg"]);
    assert_eq!(survey_paths(&catalog(4), &one, None), owned(&[NAMES[4], NAMES[5]]));
}

#[test]
fn the_current_cell_uses_the_presented_member() {
    let paths = survey_paths(&catalog(1), &SurveyMarks::default(), Some("C:\\p\\b.cr2"));

    assert_eq!(paths[0], "C:\\p\\b.cr2");
    assert_eq!(paths[1], NAMES[2]);
}

#[test]
fn a_fifth_mark_is_refused_and_toggling_again_unmarks() {
    let mut marks = marks(&NAMES[..4]);

    assert_eq!(marks.toggle(NAMES[4]), MarkOutcome::Full);
    assert!(!marks.contains(NAMES[4]));
    assert_eq!(marks.toggle("c:\\P\\A.jpg"), MarkOutcome::Unmarked);
    assert_eq!(marks.toggle(NAMES[4]), MarkOutcome::Marked);
    assert_eq!(marks.paths(), owned(&[NAMES[1], NAMES[2], NAMES[3], NAMES[4]]));
}

#[test]
fn a_survey_needs_two_to_four_photos() {
    let mut survey = SurveyViewModel::default();

    assert!(!survey.start(owned(&NAMES[..1]), NAMES[0]));
    assert!(!survey.start(owned(&NAMES[..5]), NAMES[0]));
    assert!(!survey.is_open());
    assert!(!survey.clear());

    assert!(survey.start(owned(&NAMES[..2]), "unknown"));
    assert_eq!(survey.selected_path(), Some(NAMES[0]));
    assert!(!survey.select(0), "already selected");
    assert!(!survey.select(2), "out of range");
    assert!(survey.select(1));
    assert!(survey.clear());
    assert_eq!(survey.selected_path(), None);
}

#[test]
fn dropping_keeps_the_place_and_clamps_at_the_end() {
    let mut survey = SurveyViewModel::default();
    assert!(survey.start(owned(&NAMES[..4]), NAMES[1]));

    assert_eq!(survey.drop_selected().as_deref(), Some(NAMES[1]));
    assert_eq!(survey.selected_path(), Some(NAMES[2]));
    assert!(survey.select(2));
    assert_eq!(survey.drop_selected().as_deref(), Some(NAMES[3]));
    assert_eq!(survey.selected_path(), Some(NAMES[2]));
    assert_eq!(survey.cells().len(), 2);
}

#[test]
fn the_selected_cell_loads_first_and_done_cells_are_skipped() {
    let mut survey = SurveyViewModel::default();
    assert!(survey.start(owned(&NAMES[..3]), NAMES[1]));

    assert_eq!(survey.next_unloaded(), Some(NAMES[1]));
    assert!(survey.set_image(NAMES[1], image()));
    assert_eq!(survey.next_unloaded(), Some(NAMES[0]));
    assert!(survey.set_failed(NAMES[0]));
    assert_eq!(survey.next_unloaded(), Some(NAMES[2]));
    assert!(survey.set_image(NAMES[2], image()));
    assert_eq!(survey.next_unloaded(), None);

    assert!(survey.cells()[0].failed());
    assert!(survey.cells()[1].image().is_some());
    assert!(!survey.set_image(NAMES[5], image()), "no such cell");
    assert!(!survey.set_failed(NAMES[5]));
}

#[test]
fn a_rename_moves_the_mark_and_drops_a_mark_left_on_the_new_name() {
    // c.jpg is a mark of a file that is gone; a.jpg takes its name.
    let mut marks = marks(&[NAMES[0], NAMES[2], NAMES[3]]);
    let renames: PathKeyMap = [(NAMES[0].to_owned(), NAMES[2].to_owned())].into_iter().collect();

    marks.retarget(&renames);

    assert_eq!(marks.paths(), [NAMES[2], NAMES[3]]);
}

#[test]
fn retaining_cells_keeps_the_selection_on_its_photo_or_reports_it_lost() {
    let mut survey = SurveyViewModel::default();
    let paths = NAMES[..4].iter().map(|path| (*path).to_owned()).collect();
    assert!(survey.start(paths, NAMES[2]));

    assert!(survey.retain_cells(|path| path != NAMES[0]));
    assert_eq!(survey.selected_path(), Some(NAMES[2]));
    assert!(!survey.retain_cells(|path| path != NAMES[2]));
    assert_eq!(survey.cells().len(), 2);
}

#[test]
fn remove_keeping_place_keeps_a_kept_selection_and_passes_a_removed_one_on() {
    // (selected, removed, cells left, selected after)
    for (selected, removed, left, after) in [
        (2, &[0][..], &[1, 2, 3][..], 1),
        (1, &[1][..], &[0, 2, 3][..], 1),
        (3, &[3][..], &[0, 1, 2][..], 2),
        (1, &[3][..], &[0, 1, 2][..], 1),
        (2, &[0, 2][..], &[1, 3][..], 1),
        (1, &[0, 1, 2, 3][..], &[][..], 0),
    ] {
        let mut survey = SurveyViewModel::default();
        assert!(survey.start(owned(&NAMES[..4]), NAMES[selected]));

        survey.remove_keeping_place(|path| !removed.iter().any(|&at| NAMES[at] == path));

        let cells: Vec<&str> = survey.cells().iter().map(SurveyCell::path).collect();
        let expected: Vec<&str> = left.iter().map(|&at| NAMES[at]).collect();
        assert_eq!(cells, expected, "selected {selected}, removed {removed:?}");
        assert_eq!(
            survey.selected_index(),
            after,
            "selected {selected}, removed {removed:?}"
        );
    }
}
