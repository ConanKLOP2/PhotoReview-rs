//! "Recent folders" of `MainViewModel` on files under a `TempRoot`. Rust-only, no C# counterpart.

use crate::support;

use std::path::PathBuf;
use std::sync::Arc;

use pr_app::menus::recent::RecentAction;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::recent_folders::RecentFoldersStore;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

fn connect(env: &mut MainEnv) -> Arc<RecentFoldersStore> {
    let file = env.root.join("data").join("recent-folders.json");
    let store = Arc::new(RecentFoldersStore::new(Arc::new(PhysicalFileSystem), file));
    env.vm.set_recent_store(Arc::clone(&store));
    store
}

#[test]
fn the_folders_shown_are_kept_newest_first_and_saved() {
    let mut env = MainEnv::new();
    let store = connect(&mut env);
    let (first, _) = env.images("first", &["1.jpg"]);
    let (second, _) = env.images("second", &["1.jpg"]);

    env.open(&first);
    env.open(&second);
    env.open(&first);

    assert_eq!(env.vm.recent_folders(), [first.clone(), second.clone()]);
    assert_eq!(store.load().expect("load"), [first, second]);
    assert!(env.vm.recent_menu_state().is_some());
}

#[test]
fn a_folder_that_is_gone_is_said_and_taken_off_the_list() {
    let mut env = MainEnv::new();
    let store = connect(&mut env);
    let gone = env.root.join("gone").to_string_lossy().into_owned();
    store.push(&gone).expect("push");
    env.vm.set_recent_store(Arc::clone(&store));

    env.vm.apply_recent_action(&RecentAction::Open(gone));
    env.settle();

    assert!(env.vm.recent_folders().is_empty());
    assert!(store.load().expect("load").is_empty());
    assert!(env.vm.status_text().contains("taken off the list"));
}

#[test]
fn the_picker_starts_at_the_last_folder_while_nothing_is_open() {
    let mut env = MainEnv::new();
    let store = connect(&mut env);
    let (folder, _) = env.images("album", &["1.jpg"]);
    store.push(&folder).expect("push");
    env.vm.set_recent_store(store);

    env.vm.pick_and_open_folder();

    assert_eq!(*lock(&env.dialog.pick_initials), [Some(PathBuf::from(folder))]);
}

#[test]
fn a_folder_with_only_subfolders_says_how_to_open_one_and_the_picker_starts_there() {
    let mut env = MainEnv::new();
    let (inner, _) = env.images("card/day1", &["1.jpg"]);
    let card = PathBuf::from(inner)
        .parent()
        .expect("parent")
        .to_string_lossy()
        .into_owned();

    env.open(&card);

    let shown = env.vm.overlay_model().center_message_text;
    assert!(shown.contains("Ctrl+O"), "{shown}");
    env.vm.pick_and_open_folder();
    assert_eq!(*lock(&env.dialog.pick_initials), [Some(PathBuf::from(card))]);
}
