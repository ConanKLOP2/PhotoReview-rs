//! The pure selection model (multi-select, S1). Rust-only, no C# counterpart.

use pr_app::viewmodels::selection::{ListStamp, PhotoSelection, SelectOp};

const STAMP: ListStamp = ListStamp { folder: 3, list: 7 };

fn photos(count: usize) -> Vec<String> {
    (0..count).map(|i| format!("C:\\p\\{i:04}.jpg")).collect()
}

fn picked(selection: &PhotoSelection, visible: &[String]) -> Vec<usize> {
    visible
        .iter()
        .enumerate()
        .filter(|(_, path)| selection.contains(path, STAMP))
        .map(|(index, _)| index)
        .collect()
}

#[test]
fn toggle_adds_to_the_shown_photo_and_drops_back_to_nothing() {
    let visible = photos(5);
    let mut selection = PhotoSelection::default();

    assert_eq!(selection.apply(SelectOp::Toggle(3), &visible, 1, STAMP), None);
    assert_eq!(picked(&selection, &visible), [1, 3]);
    assert_eq!(selection.len(STAMP), 2);

    assert_eq!(selection.apply(SelectOp::Toggle(4), &visible, 1, STAMP), None);
    assert_eq!(picked(&selection, &visible), [1, 3, 4]);

    assert_eq!(selection.apply(SelectOp::Toggle(3), &visible, 1, STAMP), None);
    assert_eq!(picked(&selection, &visible), [1, 4]);

    assert_eq!(selection.apply(SelectOp::Toggle(4), &visible, 1, STAMP), None);
    assert_eq!(selection.len(STAMP), 0);
}

#[test]
fn toggle_of_the_shown_photo_moves_to_the_nearest_selected_one() {
    let visible = photos(8);
    let mut selection = PhotoSelection::default();
    let paths: Vec<String> = [0, 4, 6].iter().map(|&i| visible[i].clone()).collect();
    selection.replace(&paths, &visible[4], STAMP);

    assert_eq!(selection.apply(SelectOp::Toggle(4), &visible, 4, STAMP), Some(6));
    assert_eq!(picked(&selection, &visible), [0, 6]);

    // One photo left: it becomes current and the set is empty.
    assert_eq!(selection.apply(SelectOp::Toggle(6), &visible, 6, STAMP), Some(0));
    assert_eq!(selection.len(STAMP), 0);
}

#[test]
fn toggle_of_the_shown_photo_prefers_an_earlier_one_that_is_nearer() {
    let visible = photos(8);
    let mut selection = PhotoSelection::default();
    let paths: Vec<String> = [2, 4, 7].iter().map(|&i| visible[i].clone()).collect();
    selection.replace(&paths, &visible[4], STAMP);

    assert_eq!(selection.apply(SelectOp::Toggle(4), &visible, 4, STAMP), Some(2));
}

#[test]
fn toggle_of_the_shown_photo_takes_the_later_of_two_equally_near() {
    let visible = photos(5);
    let mut selection = PhotoSelection::default();
    selection.apply(SelectOp::All, &visible, 2, STAMP);

    assert_eq!(selection.apply(SelectOp::Toggle(2), &visible, 2, STAMP), Some(3));
}

#[test]
fn toggle_of_the_shown_photo_with_no_selection_selects_nothing() {
    let visible = photos(3);
    let mut selection = PhotoSelection::default();

    assert_eq!(selection.apply(SelectOp::Toggle(1), &visible, 1, STAMP), None);
    assert_eq!(selection.len(STAMP), 0);
    assert_eq!(selection.revision, 0);
}

#[test]
fn range_runs_backward_and_forward_and_replaces_the_set() {
    let visible = photos(8);
    let mut selection = PhotoSelection::default();

    assert_eq!(selection.apply(SelectOp::Range(2), &visible, 5, STAMP), None);
    assert_eq!(picked(&selection, &visible), [2, 3, 4, 5]);

    assert_eq!(selection.apply(SelectOp::Range(6), &visible, 5, STAMP), None);
    assert_eq!(picked(&selection, &visible), [5, 6]);

    assert_eq!(selection.apply(SelectOp::Range(5), &visible, 5, STAMP), None);
    assert_eq!(selection.len(STAMP), 0);
}

#[test]
fn an_index_outside_the_list_changes_nothing() {
    let visible = photos(4);
    let mut selection = PhotoSelection::default();
    selection.apply(SelectOp::Range(2), &visible, 0, STAMP);
    let revision = selection.revision;

    for (op, current) in [(SelectOp::Toggle(4), 0), (SelectOp::Range(4), 0), (SelectOp::All, 4)] {
        assert_eq!(selection.apply(op, &visible, current, STAMP), None);
    }

    assert_eq!(picked(&selection, &visible), [0, 1, 2]);
    assert_eq!(selection.revision, revision);
}

#[test]
fn never_one_photo_and_the_shown_one_is_always_in() {
    let visible = photos(4);
    let mut ops = vec![SelectOp::All];
    for index in 0..visible.len() {
        ops.push(SelectOp::Toggle(index));
        ops.push(SelectOp::Range(index));
    }
    for first in &ops {
        for second in &ops {
            for third in &ops {
                for start in 0..visible.len() {
                    let mut selection = PhotoSelection::default();
                    let mut current = start;
                    for &op in [first, second, third] {
                        if let Some(next) = selection.apply(op, &visible, current, STAMP) {
                            current = next;
                        }
                        let count = selection.len(STAMP);
                        assert_ne!(count, 1, "{first:?} {second:?} {third:?} from {start}");
                        assert!(
                            count == 0 || selection.contains(&visible[current], STAMP),
                            "{first:?} {second:?} {third:?} from {start}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn letter_case_does_not_matter() {
    let visible = vec![
        "C:\\p\\Ảnh.JPG".to_owned(),
        "C:\\p\\b.jpg".to_owned(),
        "C:\\p\\c.jpg".to_owned(),
    ];
    let mut selection = PhotoSelection::default();
    let typed = vec!["c:\\P\\ảNH.jpg".to_owned(), "C:\\P\\B.JPG".to_owned()];
    selection.replace(&typed, "C:\\p\\ảnh.jpg", STAMP);

    assert_eq!(selection.len(STAMP), 2);
    assert!(selection.contains(&visible[0], STAMP));
    assert!(!selection.follow("c:\\p\\B.jpg", STAMP));
    assert_eq!(selection.ordered(&visible, STAMP), visible[..2]);
}

#[test]
fn replace_never_adds_a_path_and_needs_the_shown_photo() {
    let visible = photos(4);
    let mut selection = PhotoSelection::default();

    selection.replace(&visible[1..3], &visible[0], STAMP);
    assert_eq!(selection.len(STAMP), 0);

    selection.replace(&visible[1..3], &visible[1], STAMP);
    assert_eq!(picked(&selection, &visible), [1, 2]);

    selection.replace(&visible[2..], &visible[0], STAMP);
    assert_eq!(selection.len(STAMP), 0);

    let twice = vec![visible[0].clone(), visible[0].clone()];
    selection.replace(&twice, &visible[0], STAMP);
    assert_eq!(selection.len(STAMP), 0);
}

#[test]
fn next_then_previous_does_not_revive_the_set() {
    let visible = photos(4);
    let mut selection = PhotoSelection::default();
    selection.apply(SelectOp::Range(1), &visible, 0, STAMP);

    assert!(!selection.follow(&visible[1], STAMP));
    assert_eq!(selection.len(STAMP), 2);
    assert!(selection.follow(&visible[2], STAMP));
    assert!(!selection.follow(&visible[1], STAMP));
    assert_eq!(selection.len(STAMP), 0);
}

#[test]
fn another_stamp_reads_as_empty_and_does_not_revive() {
    let visible = photos(4);
    for other in [ListStamp { folder: 4, ..STAMP }, ListStamp { list: 8, ..STAMP }] {
        let mut selection = PhotoSelection::default();
        selection.apply(SelectOp::All, &visible, 0, STAMP);

        assert_eq!(selection.len(other), 0);
        assert!(!selection.contains(&visible[0], other));
        assert!(selection.ordered(&visible, other).is_empty());
        assert!(selection.follow(&visible[0], other));
        assert_eq!(selection.len(STAMP), 0);
    }
}

#[test]
fn toggle_under_another_stamp_starts_again() {
    let visible = photos(4);
    let other = ListStamp { list: 8, ..STAMP };
    let mut selection = PhotoSelection::default();
    selection.apply(SelectOp::All, &visible, 0, STAMP);

    selection.apply(SelectOp::Toggle(2), &visible, 0, other);

    assert_eq!(
        selection.ordered(&visible, other),
        [visible[0].clone(), visible[2].clone()]
    );
    assert_eq!(selection.len(STAMP), 0);
}

#[test]
fn revision_changes_with_the_set_only() {
    let visible = photos(4);
    let mut selection = PhotoSelection::default();
    assert!(!selection.clear());
    assert_eq!(selection.revision, 0);

    selection.apply(SelectOp::All, &visible, 0, STAMP);
    assert_eq!(selection.revision, 1);
    selection.apply(SelectOp::All, &visible, 0, STAMP);
    selection.follow(&visible[1], STAMP);
    assert_eq!(selection.revision, 1);

    assert!(selection.clear());
    assert_eq!(selection.revision, 2);

    // One non-empty set to another under the same stamp.
    selection.apply(SelectOp::Range(1), &visible, 0, STAMP);
    assert_eq!(selection.revision, 3);
    selection.apply(SelectOp::Toggle(2), &visible, 0, STAMP);
    assert_eq!(selection.revision, 4);
}

#[test]
fn five_thousand_photos_keep_their_order() {
    let visible = photos(5000);
    let mut selection = PhotoSelection::default();

    selection.apply(SelectOp::All, &visible, 2500, STAMP);
    assert_eq!(selection.len(STAMP), 5000);
    assert_eq!(selection.ordered(&visible, STAMP), visible);

    assert_eq!(
        selection.apply(SelectOp::Toggle(2500), &visible, 2500, STAMP),
        Some(2501)
    );
    assert_eq!(selection.len(STAMP), 4999);
}
