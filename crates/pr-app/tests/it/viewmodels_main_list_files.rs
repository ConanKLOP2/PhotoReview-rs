//! Move, copy, delete, rename and Undo in a collection shown across folders (Rust-only). Temporary photos and a fake
//! Recycle Bin only.

use crate::support;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use pr_app::coordinators::folder_load::state::ListReport;
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::localization::batch_texts;
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::layout::WorkspaceView;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::meta::{ExifMeta, FlagValue, Stars, XmpMeta};
use pr_core::library::view::Filter;
use pr_core::metadata::LabelNames;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use support::main_env::{MainEnv, RecordingOwnership};
use support::preview_fakes::lock;

/// The configured actions of the fixture: Move to `Sorted`, Copy to `Backup`, Recycle.
const MOVE: i32 = 0;
const COPY: i32 = 1;
const RECYCLE: i32 = 2;
const WORKER: &str = "batch-files";

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// Five stars for every photo but `b.jpg`.
struct StarsButB;

impl MetadataSource for StarsButB {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        XmpMeta {
            rating: Stars::from_value(if MainEnv::leaf(photo) == "b.jpg" { 0 } else { 5 }),
            flag: FlagValue::Unflagged,
            label: None,
            ..Default::default()
        }
    }
}

struct IdleGate;

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

/// The collection `Trip` holds photos of the folders `one` and `two`; `one` is open.
struct Rig {
    env: MainEnv,
    store: Arc<CollectionStore>,
    file: PathBuf,
    one: String,
    two: String,
}

impl Rig {
    fn with(in_one: &[&str], in_two: &[&str]) -> Self {
        let mut env = MainEnv::new();
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let (one, mut members) = env.images("one", in_one);
        let (two, others) = env.images("two", in_two);
        members.extend(others);
        let file = env.root.join("data").join("collections.json");
        let store = Arc::new(CollectionStore::new(Arc::new(PhysicalFileSystem), file.clone()));
        store.add("Trip", &members).expect("collection");
        env.vm.set_collection_store(Arc::clone(&store));
        env.open(&one);
        Self {
            env,
            store,
            file,
            one,
            two,
        }
    }

    /// a.jpg and c.jpg in `one`, b.jpg in `two`: the list alternates between the folders.
    fn mixed() -> Self {
        Self::with(&["a.jpg", "c.jpg"], &["b.jpg"])
    }

    fn show(&mut self) {
        self.env.vm.open_collection_everywhere("Trip");
        self.env.settle();
        assert!(self.env.vm.is_list_view());
    }

    fn next(&mut self) {
        self.env.vm.next();
        self.env.settle();
    }

    fn run(&mut self, action: i32) {
        self.env.vm.run_action(action);
        self.env.settle();
    }

    fn undo(&mut self) {
        self.env.vm.undo();
        self.env.settle();
    }

    fn one(&self, relative: &str) -> PathBuf {
        Path::new(&self.one).join(relative)
    }

    fn two(&self, relative: &str) -> PathBuf {
        Path::new(&self.two).join(relative)
    }

    fn current(&self) -> String {
        MainEnv::leaf(self.env.vm.catalog().current().expect("photo").path())
    }

    /// Whether the collection holds a path ending in `tail`.
    fn member(&self, tail: &Path) -> bool {
        let tail = tail.to_string_lossy().to_ascii_lowercase();
        self.store
            .load()
            .expect("collections")
            .iter()
            .flat_map(|collection| &collection.members)
            .any(|member| member.to_ascii_lowercase().ends_with(&tail))
    }

    fn select_all(&mut self) {
        self.env.vm.show_view(WorkspaceView::Grid);
        self.env.settle();
        self.env.vm.select_all_shown();
        self.env.settle();
    }

    fn question(&self) -> String {
        lock(&self.env.dialog.confirmations)
            .first()
            .expect("question")
            .1
            .clone()
    }
}

#[test]
fn a_move_goes_to_the_folder_beside_the_photo_and_its_undo_returns_it_to_its_place() {
    let mut rig = Rig::mixed();
    rig.show();
    rig.next();
    assert_eq!(rig.current(), "b.jpg");

    rig.run(MOVE);

    assert!(rig.two("Sorted/b.jpg").is_file());
    assert!(!rig.one("Sorted").exists());
    assert_eq!(rig.env.names(), ["a.jpg", "c.jpg"]);
    assert!(rig.member(&Path::new("two").join("Sorted").join("b.jpg")));

    rig.undo();

    assert!(rig.env.vm.is_list_view());
    assert!(rig.two("b.jpg").is_file());
    assert!(!rig.two("Sorted/b.jpg").exists());
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(rig.current(), "b.jpg");
}

#[test]
fn a_moved_photo_is_shown_under_its_new_path_when_the_list_is_read_again_and_its_undo_replaces_that_entry() {
    let mut rig = Rig::mixed();
    rig.show();
    rig.next();
    rig.run(MOVE);

    rig.env.vm.run_list_again();
    rig.env.settle();
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
    let shown = rig.env.vm.catalog().paths()[1].clone();
    assert!(shown.contains("Sorted"), "{shown}");

    rig.undo();

    assert!(rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
    let shown = rig.env.vm.catalog().paths()[1].clone();
    assert!(!shown.contains("Sorted"), "{shown}");
    assert!(rig.two("b.jpg").is_file());
}

#[test]
fn a_delete_in_a_list_and_its_undo() {
    let mut rig = Rig::mixed();
    rig.show();
    rig.next();

    rig.env.vm.recycle();
    rig.env.settle();
    assert_eq!(rig.env.bin.recycled().len(), 1);
    assert_eq!(rig.env.names(), ["a.jpg", "c.jpg"]);

    rig.undo();

    assert!(rig.env.vm.is_list_view());
    assert!(rig.two("b.jpg").is_file());
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert!(rig.env.bin.permanently_deleted().is_empty());
}

#[test]
fn a_copy_keeps_the_photo_listed_and_an_undo_changes_nothing() {
    let mut rig = Rig::mixed();
    rig.show();
    rig.next();

    rig.run(COPY);
    assert!(rig.two("Backup/b.jpg").is_file());
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);

    // As in a folder, a Copy has no Undo.
    rig.undo();

    assert!(rig.env.vm.is_list_view());
    assert!(rig.two("Backup/b.jpg").is_file());
    assert!(rig.two("b.jpg").is_file());
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
}

#[test]
fn a_rename_in_a_list_and_its_undo() {
    let mut rig = Rig::mixed();
    rig.show();
    rig.next();

    rig.env.vm.rename_current("z");
    rig.env.settle();
    assert!(rig.two("z.jpg").is_file());
    assert_eq!(rig.env.names(), ["a.jpg", "z.jpg", "c.jpg"]);
    assert!(rig.member(&Path::new("two").join("z.jpg")));

    rig.undo();

    assert!(rig.env.vm.is_list_view());
    assert!(rig.two("b.jpg").is_file());
    assert!(!rig.two("z.jpg").exists());
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
}

fn undo_outside_the_list_says_so(ownership: bool) {
    let mut rig = Rig::mixed();
    let (other, _) = rig.env.images("other", &["x.jpg", "y.jpg"]);
    rig.env.open(&other);
    rig.run(MOVE);
    let one = rig.one.clone();
    rig.env.open(&one);
    rig.show();
    if ownership {
        // As the real window: the open asks for the folder first.
        rig.env.vm.set_folder_ownership(Some(RecordingOwnership::new()));
    }

    rig.env.vm.undo();
    rig.env.settle_holding("the reopen", &["Scan"], |_| false);
    assert_eq!(
        rig.env.vm.status_text(),
        workspace_texts::text_for("en", WorkspaceText::UndoLeavesList)
    );
    rig.env.settle();

    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["x.jpg", "y.jpg"]);
    assert_eq!(rig.current(), "x.jpg");
}

#[test]
fn an_undo_of_an_action_on_a_photo_the_list_does_not_hold_says_so_and_opens_its_folder() {
    undo_outside_the_list_says_so(false);
}

#[test]
fn an_undo_that_leaves_a_list_says_so_when_the_folder_is_asked_for_first() {
    undo_outside_the_list_says_so(true);
}

/// The list stays and holds `a.jpg`, `b.jpg` and `c.jpg` under their old paths, each once.
fn assert_list_back(rig: &Rig) {
    assert!(rig.env.vm.is_list_view());
    let mut names = rig.env.names();
    names.sort();
    assert_eq!(names, ["a.jpg", "b.jpg", "c.jpg"]);
    assert!(rig.env.vm.catalog().paths().iter().all(|path| !path.contains("Sorted")));
    assert!(rig.one("a.jpg").is_file());
}

#[test]
fn an_undo_of_a_move_made_in_the_folder_stays_in_a_list_that_has_the_photo_at_its_new_place() {
    let mut rig = Rig::mixed();
    rig.run(MOVE);
    assert!(rig.one("Sorted/a.jpg").is_file());
    rig.show();

    rig.undo();

    assert_list_back(&rig);
}

#[test]
fn an_undo_of_a_rename_made_in_the_folder_stays_in_a_list_that_has_the_new_name() {
    let mut rig = Rig::mixed();
    rig.env.vm.rename_current("z");
    rig.env.settle();
    assert!(rig.one("z.jpg").is_file());
    rig.show();

    rig.undo();

    assert_list_back(&rig);
    assert!(!rig.one("z.jpg").exists());
}

#[test]
fn a_batch_undo_of_a_move_made_in_the_folder_stays_in_a_list_that_has_the_photos() {
    let mut rig = Rig::mixed();
    rig.select_all();
    rig.run(MOVE);
    assert!(rig.one("Sorted/c.jpg").is_file());
    rig.show();

    rig.undo();

    assert_list_back(&rig);
}

#[test]
fn an_undo_removes_the_moved_entry_a_filter_hides() {
    let mut rig = Rig::mixed();
    rig.env.vm.set_metadata_index(Arc::new(StarsButB), Arc::new(IdleGate));
    rig.show();
    rig.next();
    rig.run(MOVE);
    rig.env.vm.run_list_again();
    rig.env.settle();
    let five = Filter {
        ratings: vec![Stars::from_value(5)],
        ..Filter::default()
    };
    rig.env.vm.apply_library_view(five, None);
    rig.env.settle();
    assert_eq!(rig.env.names(), ["a.jpg", "c.jpg"]);
    assert_eq!(rig.env.vm.catalog().hidden_count(), 1);

    rig.undo();
    rig.env.vm.apply_library_view(Filter::default(), None);
    rig.env.settle();

    assert_eq!(rig.env.vm.catalog().hidden_count(), 0);
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert!(rig.env.vm.catalog().paths().iter().all(|path| !path.contains("Sorted")));
}

#[test]
fn a_batch_undo_that_leaves_a_list_says_so() {
    let mut rig = Rig::mixed();
    let (other, _) = rig.env.images("other", &["x.jpg", "y.jpg"]);
    rig.env.open(&other);
    rig.select_all();
    rig.run(MOVE);
    let one = rig.one.clone();
    rig.env.open(&one);
    rig.show();

    rig.env.vm.undo();
    rig.env.settle_holding("the reopen", &["Scan"], |_| false);
    assert_eq!(
        rig.env.vm.status_text(),
        workspace_texts::text_for("en", WorkspaceText::UndoLeavesList)
    );
    rig.env.settle();

    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["x.jpg", "y.jpg"]);
}

#[test]
fn a_file_another_window_moved_first_is_not_acted_on() {
    let mut rig = Rig::mixed();
    rig.show();
    std::fs::rename(rig.one("a.jpg"), rig.one("elsewhere.jpg")).expect("the other window");

    rig.run(MOVE);

    assert!(rig.one("elsewhere.jpg").is_file());
    assert!(!rig.one("Sorted/a.jpg").exists());
    assert!(rig.member(&Path::new("one").join("a.jpg")));
}

#[test]
fn an_undo_does_not_touch_a_destination_another_window_moved() {
    let mut rig = Rig::mixed();
    rig.show();
    rig.run(MOVE);
    std::fs::rename(rig.one("Sorted/a.jpg"), rig.one("Sorted/elsewhere.jpg")).expect("the other window");

    rig.undo();

    assert!(rig.one("Sorted/elsewhere.jpg").is_file());
    assert!(!rig.one("a.jpg").exists());
    assert_eq!(rig.env.names(), ["b.jpg", "c.jpg"]);
}

#[test]
fn a_target_name_already_taken_leaves_both_files() {
    let mut rig = Rig::mixed();
    std::fs::create_dir_all(rig.one("Sorted")).expect("folder");
    std::fs::write(rig.one("Sorted/a.jpg"), b"other").expect("taken");
    rig.show();

    rig.run(MOVE);

    assert!(rig.one("a.jpg").is_file());
    assert_eq!(std::fs::read(rig.one("Sorted/a.jpg")).expect("read"), b"other");
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
}

#[test]
fn a_move_the_collection_never_followed_shows_as_missing_and_loses_no_file() {
    let mut rig = Rig::mixed();
    rig.show();
    let before = std::fs::read(&rig.file).expect("collections");
    rig.run(MOVE);
    // As after a crash between the move and the write of the collections.
    std::fs::write(&rig.file, before).expect("restore");
    let one = rig.one.clone();
    rig.env.open(&one);

    rig.show();

    assert!(rig.one("Sorted/a.jpg").is_file());
    assert_eq!(rig.env.names(), ["b.jpg", "c.jpg"]);
    let report = ListReport {
        missing_files: 1,
        ..ListReport::default()
    };
    assert_eq!(rig.env.vm.status_text(), workspace_texts::list_loaded("en", 2, &report));
}

#[test]
fn a_batch_delete_of_two_folders_says_so_and_its_undo_restores_the_list_order() {
    let mut rig = Rig::mixed();
    rig.show();
    rig.select_all();

    rig.run(RECYCLE);

    let question = format!(
        "{}{}",
        batch_texts::confirm_delete("en", 3, 3, 0, 0, false),
        batch_texts::folders_line("en", 2)
    );
    assert_eq!(rig.question(), question);
    assert_eq!(rig.env.bin.recycled().len(), 3);
    assert!(rig.env.names().is_empty());

    rig.undo();

    assert!(rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert!(rig.two("b.jpg").is_file());
}

#[test]
fn a_batch_undo_after_the_list_was_read_again_stays_in_the_list() {
    let mut rig = Rig::mixed();
    rig.show();
    rig.select_all();
    rig.run(MOVE);
    assert!(rig.one("Sorted/a.jpg").is_file());
    assert!(rig.two("Sorted/b.jpg").is_file());
    rig.env.vm.run_list_again();
    rig.env.settle();

    rig.undo();

    assert!(rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert!(rig.env.vm.catalog().paths().iter().all(|path| !path.contains("Sorted")));
    assert!(rig.one("a.jpg").is_file());
}

#[test]
fn the_same_name_from_two_folders_moves_once() {
    let mut rig = Rig::with(&["a.jpg"], &["a.jpg"]);
    let target = rig.env.folder("target");
    *lock(&rig.env.picker.answer) = Some(target.clone());
    rig.show();
    rig.select_all();

    rig.env.vm.move_to_folder(true);
    rig.env.settle();

    let question = rig.question();
    assert!(
        question.contains("same name as another selected photo: 1"),
        "{question}"
    );
    assert!(Path::new(&target).join("a.jpg").is_file());
    assert!(!rig.one("a.jpg").exists());
    assert!(rig.two("a.jpg").is_file());
}

#[test]
fn a_cancelled_batch_stops_after_the_running_file() {
    let mut rig = Rig::mixed();
    rig.show();
    rig.select_all();
    rig.env.vm.run_action(MOVE);
    assert!(rig.env.runner.run_tagged(WORKER), "the plan");
    rig.env.pump();

    assert!(rig.env.vm.cancel_batch());
    rig.env.settle();

    assert!(rig.one("Sorted/a.jpg").is_file());
    assert!(rig.two("b.jpg").is_file());
    assert!(rig.one("c.jpg").is_file());
    assert_eq!(rig.env.names(), ["b.jpg", "c.jpg"]);
    assert_eq!(rig.env.vm.selected_count(), 2);
}
