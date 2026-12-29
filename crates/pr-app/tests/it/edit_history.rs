//! The edit history of Develop as a list of states (`viewmodels/edit_history.rs`). Rust-only, no C# counterpart. The
//! undo cases through the view model are in `workspace_state`.

use pr_app::viewmodels::edit_history::{EDIT_HISTORY_LIMIT, EditHistory};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::file_actions::rename::PathKeyMap;

const PHOTO: &str = "C:\\p\\a.jpg";

const PICTURE: Fingerprint = Fingerprint {
    hash: [1; 32],
    length: 10,
};

/// Another picture that starts alike: only the length differs.
const OTHER: Fingerprint = Fingerprint {
    hash: [1; 32],
    length: 11,
};

fn recipe(exposure: i32) -> EditRecipe {
    EditRecipe {
        exposure,
        ..EditRecipe::default()
    }
}

/// The exposures of the states and the current index.
fn shown(history: &EditHistory, photo: &str, current: i32) -> Option<(Vec<i32>, usize)> {
    history
        .view(photo, PICTURE, &recipe(current))
        .map(|(states, at)| (states.iter().map(|state| state.exposure).collect(), at))
}

/// Exposure 0, 10, 20, 30; the current state is 30.
fn three_steps() -> EditHistory {
    let mut history = EditHistory::default();
    for from in [0, 10, 20] {
        history.push(PHOTO, PICTURE, recipe(from), recipe(from + 10));
    }
    history
}

#[test]
fn undo_and_redo_walk_the_states_and_stop_at_the_ends() {
    let mut history = three_steps();
    assert_eq!(history.redo(PHOTO, PICTURE, &recipe(30)), None);
    assert_eq!(history.undo(PHOTO, PICTURE, &recipe(30)), Some(recipe(20)));
    assert_eq!(history.undo("c:\\P\\A.JPG", PICTURE, &recipe(20)), Some(recipe(10)));
    assert_eq!(history.undo(PHOTO, PICTURE, &recipe(10)), Some(recipe(0)));
    assert_eq!(history.undo(PHOTO, PICTURE, &recipe(0)), None);
    assert_eq!(shown(&history, PHOTO, 0), Some((vec![0, 10, 20, 30], 0)));
    assert_eq!(history.redo(PHOTO, PICTURE, &recipe(0)), Some(recipe(10)));
    assert_eq!(shown(&history, PHOTO, 10), Some((vec![0, 10, 20, 30], 1)));
}

#[test]
fn a_change_after_undo_removes_what_could_be_redone() {
    let mut history = three_steps();
    history.undo(PHOTO, PICTURE, &recipe(30));
    history.undo(PHOTO, PICTURE, &recipe(20));
    history.push(PHOTO, PICTURE, recipe(10), recipe(55));

    assert_eq!(shown(&history, PHOTO, 55), Some((vec![0, 10, 55], 2)));
    assert_eq!(history.redo(PHOTO, PICTURE, &recipe(55)), None);
}

#[test]
fn a_change_to_the_same_recipe_is_no_step_and_keeps_the_redo_part() {
    let mut history = three_steps();
    history.undo(PHOTO, PICTURE, &recipe(30));
    history.push(PHOTO, PICTURE, recipe(20), recipe(20));

    assert_eq!(shown(&history, PHOTO, 20), Some((vec![0, 10, 20, 30], 2)));
}

#[test]
fn a_foreign_recipe_ends_the_history() {
    let mut history = three_steps();
    assert_eq!(shown(&history, PHOTO, 7), None);
    assert_eq!(history.redo(PHOTO, PICTURE, &recipe(7)), None);
    assert_eq!(shown(&history, PHOTO, 30), None);
    assert_eq!(history.undo(PHOTO, PICTURE, &recipe(30)), None);

    let mut history = three_steps();
    history.push(PHOTO, PICTURE, recipe(7), recipe(8));
    assert_eq!(shown(&history, PHOTO, 8), Some((vec![7, 8], 1)));
}

#[test]
fn another_picture_at_the_path_ends_the_history() {
    let mut history = three_steps();
    assert_eq!(history.view(PHOTO, OTHER, &recipe(30)), None);
    assert_eq!(history.undo(PHOTO, OTHER, &recipe(30)), None);
    assert_eq!(shown(&history, PHOTO, 30), None);

    let mut history = three_steps();
    history.push(PHOTO, OTHER, recipe(30), recipe(40));
    let states = [recipe(30), recipe(40)];
    assert_eq!(history.view(PHOTO, OTHER, &recipe(40)), Some((&states[..], 1)));
}

#[test]
fn a_jump_goes_to_the_row_and_adds_no_step() {
    let mut history = three_steps();
    let jumped = history.jump(PHOTO, PICTURE, &recipe(30), 1, &recipe(10));
    assert_eq!(jumped, Some(recipe(10)));
    assert_eq!(shown(&history, PHOTO, 10), Some((vec![0, 10, 20, 30], 1)));
    let jumped = history.jump(PHOTO, PICTURE, &recipe(10), 3, &recipe(30));
    assert_eq!(jumped, Some(recipe(30)));
    assert_eq!(shown(&history, PHOTO, 30), Some((vec![0, 10, 20, 30], 3)));
}

#[test]
fn a_row_that_is_not_there_any_more_is_refused_and_the_history_stays() {
    let mut history = three_steps();
    assert_eq!(history.jump(PHOTO, PICTURE, &recipe(30), 1, &recipe(20)), None);
    assert_eq!(history.jump(PHOTO, PICTURE, &recipe(30), 4, &recipe(30)), None);
    assert_eq!(shown(&history, PHOTO, 30), Some((vec![0, 10, 20, 30], 3)));

    // From a recipe the history did not lead to, it ends as undo does.
    assert_eq!(history.jump(PHOTO, PICTURE, &recipe(7), 1, &recipe(10)), None);
    assert_eq!(shown(&history, PHOTO, 30), None);
}

#[test]
fn the_oldest_step_goes_at_the_limit() {
    let mut history = EditHistory::default();
    let steps = i32::try_from(EDIT_HISTORY_LIMIT).unwrap() + 1;
    for step in 0..steps {
        history.push(PHOTO, PICTURE, recipe(step), recipe(step + 1));
    }

    let (states, at) = history.view(PHOTO, PICTURE, &recipe(steps)).unwrap();
    assert_eq!(states.len(), EDIT_HISTORY_LIMIT + 1);
    assert_eq!(at, EDIT_HISTORY_LIMIT);
    assert_eq!(states.first(), Some(&recipe(1)));
}

#[test]
fn a_renamed_photo_keeps_its_states_and_its_place_in_them() {
    let mut history = three_steps();
    history.undo(PHOTO, PICTURE, &recipe(30));
    let mut renames = PathKeyMap::new();
    renames.insert(PHOTO.to_owned(), "C:\\p\\z.jpg".to_owned());
    history.rename(&renames);

    assert_eq!(shown(&history, PHOTO, 20), None);
    assert_eq!(shown(&history, "C:\\p\\z.jpg", 20), Some((vec![0, 10, 20, 30], 2)));
}

#[test]
fn the_stamp_changes_with_every_change_of_what_a_view_shows() {
    let stamp = |history: &EditHistory, photo: &str, current: &EditRecipe| history.stamp(photo, PICTURE, current);
    let mut history = EditHistory::default();
    assert_eq!(stamp(&history, PHOTO, &recipe(0)), 0);

    // A notch adds a step, the next one rewrites it in place, the way back removes it.
    let mut seen = vec![0];
    history.push(PHOTO, PICTURE, recipe(0), recipe(10));
    seen.push(stamp(&history, PHOTO, &recipe(10)));
    history.push_notch(PHOTO, PICTURE, recipe(10), recipe(11), 3);
    seen.push(stamp(&history, PHOTO, &recipe(11)));
    history.push_notch(PHOTO, PICTURE, recipe(11), recipe(12), 3);
    seen.push(stamp(&history, PHOTO, &recipe(12)));
    history.push_notch(PHOTO, PICTURE, recipe(12), recipe(10), 3);
    seen.push(stamp(&history, PHOTO, &recipe(10)));

    let mut renames = PathKeyMap::new();
    renames.insert(PHOTO.to_owned(), "C:\\p\\z.jpg".to_owned());
    history.rename(&renames);
    assert_eq!(stamp(&history, PHOTO, &recipe(10)), 0);
    seen.push(stamp(&history, "C:\\p\\z.jpg", &recipe(10)));

    // A measured camera match is written into the states that waited for it.
    let mut waiting = recipe(10);
    waiting.raw.source = 1;
    waiting.raw.rendering = 1;
    history.push("C:\\p\\raw.jpg", PICTURE, recipe(10), waiting.clone());
    seen.push(stamp(&history, "C:\\p\\raw.jpg", &waiting));
    history.fill_camera_match("C:\\p\\raw.jpg", PICTURE, 25);
    let mut measured = waiting;
    measured.raw.base_exposure = Some(25);
    seen.push(stamp(&history, "C:\\p\\raw.jpg", &measured));

    let unique: std::collections::HashSet<u64> = seen.iter().copied().collect();
    assert_eq!(unique.len(), seen.len(), "{seen:?}");
}
