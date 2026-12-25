//! Move, Copy and the configured actions on the selected photos (ADR-D-2026-12-24, multi-select). Rust-only, no C#
//! counterpart. Temporary photos and folders and a fake Recycle Bin only. A held "batch-files" job is a file still being
//! worked on.

use crate::support;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::localization::batch_texts::{self, TransferQuestion};
use pr_app::viewmodels::main::{SelectKind, WorkspaceStore};
use pr_app::workspace::layout::WorkspaceView;
use pr_core::file_actions::batch::BatchStop;
use pr_core::file_actions::companion_texts::{self, CompanionText};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::{CollectionStore, QUICK_COLLECTION};
use pr_core::library::index::{LibraryFollow, LibraryStore, PhotoRecord, SettingsMarks, Shard, Staleness};
use pr_core::library::meta::{ExifMeta, XmpMeta};
use pr_core::metadata::LabelNames;
use pr_core::model::{FileOperationType, RawPairMode};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_test_support::{LogLevel, RecordingLog};
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

const WORKER: &str = "batch-files";
const NAMES: [&str; 5] = ["0.jpg", "1.jpg", "2.jpg", "3.jpg", "4.jpg"];
/// The configured actions of the fixture.
const MOVE_ACTION: i32 = 0;
const COPY_ACTION: i32 = 1;
const RECYCLE_ACTION: i32 = 2;

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

struct Rig {
    env: MainEnv,
    folder: String,
    paths: Vec<String>,
}

impl Rig {
    fn new() -> Self {
        Self::with(EnvOptions::default(), &NAMES)
    }

    /// `files` opened on the first, in the grid of the workspace.
    fn with(options: EnvOptions, files: &[&str]) -> Self {
        let mut env = MainEnv::with_options(options);
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let (folder, _) = env.images("album", files);
        env.open(&folder);
        env.vm.show_view(WorkspaceView::Grid);
        env.settle();
        let paths = env.vm.catalog().paths().to_vec();
        Self { env, folder, paths }
    }

    fn select_to(&mut self, last: usize) {
        let epoch = self.env.vm.folder_load_epoch();
        let path = self.env.vm.catalog().paths()[last].clone();
        self.env.vm.select_photo(&path, epoch, SelectKind::Range);
        self.env.settle();
    }

    /// 0.jpg to 2.jpg selected, 0.jpg current.
    fn with_three() -> Self {
        let mut rig = Self::new();
        rig.select_to(2);
        rig
    }

    fn run(&mut self, action: i32) {
        self.env.vm.run_action(action);
        self.env.settle();
    }

    fn undo(&mut self) {
        self.env.vm.undo();
        self.env.settle();
    }

    /// The configured action up to the question answered and the job of the first file queued.
    fn run_to_first_file(&mut self, action: i32) {
        self.env.vm.run_action(action);
        assert!(self.env.runner.run_tagged(WORKER), "the plan");
        self.env.pump();
        assert_eq!(self.env.runner.count_of(WORKER), 1, "the first file");
    }

    fn selected(&self) -> Vec<String> {
        self.env
            .vm
            .selected_photos()
            .iter()
            .map(|path| MainEnv::leaf(path))
            .collect()
    }

    fn path(&self, relative: &str) -> PathBuf {
        Path::new(&self.folder).join(relative)
    }

    fn exists(&self, relative: &str) -> bool {
        self.path(relative).exists()
    }

    fn confirmations(&self) -> Vec<(String, String)> {
        lock(&self.env.dialog.confirmations).clone()
    }

    fn errors(&self) -> Vec<(String, String)> {
        lock(&self.env.dialog.errors).clone()
    }

    fn pending_undo(&self) -> Option<usize> {
        self.env.undo.try_lock().expect("the undo lock is free").pending_batch()
    }
}

/// The question for `photos` single files to `folder`, nothing left out.
fn question(operation: FileOperationType, photos: usize, folder: &str) -> String {
    batch_texts::confirm_transfer(
        "en",
        &TransferQuestion {
            operation,
            photos,
            files: photos,
            folder,
            missing: 0,
            name_taken: &[],
            same_name: &[],
            sidecars: false,
        },
    )
}

#[test]
fn the_vietnamese_question_says_the_sidecar_files_of_a_copy_are_copied_not_moved() {
    let ask = |operation| {
        batch_texts::confirm_transfer(
            "vi",
            &TransferQuestion {
                operation,
                photos: 2,
                files: 2,
                folder: "Backup",
                missing: 0,
                name_taken: &[],
                same_name: &[],
                sidecars: true,
            },
        )
    };
    assert!(ask(FileOperationType::Copy).contains("\nCác tệp đi kèm (sidecar) cũng được sao chép theo."));
    assert!(ask(FileOperationType::Move).contains("\nCác tệp đi kèm (sidecar) cũng được chuyển theo."));
}

#[test]
fn a_configured_move_asks_once_takes_the_set_and_ctrl_z_brings_it_back() {
    let mut rig = Rig::with_three();
    rig.env.preload.clear_events();

    rig.run(MOVE_ACTION);

    let asked = rig.confirmations();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].1, question(FileOperationType::Move, 3, "Sorted"));
    assert_eq!(rig.env.names(), ["3.jpg", "4.jpg"]);
    for name in ["0.jpg", "1.jpg", "2.jpg"] {
        assert!(!rig.exists(name), "{name}");
        assert!(rig.exists(&format!("Sorted/{name}")), "{name}");
    }
    assert_eq!(rig.env.vm.selected_count(), 0);
    assert_eq!(
        rig.env.vm.status_text(),
        batch_texts::transfer_summary("en", FileOperationType::Move, 3, 0, 0)
    );
    assert_eq!(rig.pending_undo(), Some(3));
    assert_eq!(rig.env.preload.count_of("cancel"), 1);
    assert_eq!(rig.errors(), Vec::new());
    assert!(!rig.env.vm.is_file_action_in_progress());

    rig.undo();

    assert_eq!(rig.confirmations()[1].1, batch_texts::confirm_undo_move("en", 3));
    assert_eq!(rig.env.names(), NAMES);
    for name in NAMES {
        assert!(rig.exists(name), "{name}");
    }
    assert!(!rig.exists("Sorted/0.jpg"));
    assert_eq!(rig.env.vm.status_text(), batch_texts::undo_summary("en", 3, 3));
    assert_eq!(rig.pending_undo(), None);
}

#[test]
fn a_batch_move_says_which_sidecars_the_photos_took_over_at_the_destination() {
    let options = EnvOptions {
        carry_sidecars: true,
        ..EnvOptions::default()
    };
    let mut rig = Rig::with(options, &NAMES);
    std::fs::create_dir_all(rig.path("Sorted")).expect("destination");
    std::fs::write(rig.path("Sorted/1.xmp"), "stray").expect("sidecar");
    rig.select_to(2);

    rig.run(MOVE_ACTION);

    let summary = batch_texts::transfer_summary("en", FileOperationType::Move, 3, 0, 0);
    assert_eq!(
        rig.env.vm.status_text(),
        format!("{summary} {}", batch_texts::sidecar_notes("en")),
        "no file names over the picture"
    );
    assert_eq!(
        rig.errors(),
        [(
            batch_texts::transfer_title("en", FileOperationType::Move),
            format!(
                "{summary} {}",
                companion_texts::text_for("en", CompanionText::TakenOver("1.xmp"))
            )
        )]
    );
}

#[test]
fn the_log_names_every_sidecar_the_dialog_of_a_batch_leaves_out() {
    let options = EnvOptions {
        carry_sidecars: true,
        ..EnvOptions::default()
    };
    let names: Vec<String> = (0..=batch_texts::MAX_LISTED_NAMES)
        .map(|index| format!("{index:02}.jpg"))
        .collect();
    let files: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut rig = Rig::with(options, &files);
    std::fs::create_dir_all(rig.path("Sorted")).expect("destination");
    for index in 0..files.len() {
        std::fs::write(rig.path(&format!("Sorted/{index:02}.xmp")), "stray").expect("sidecar");
    }
    rig.select_to(files.len() - 1);

    rig.run(MOVE_ACTION);

    let errors = rig.errors();
    assert_eq!(errors.len(), 1);
    assert!(errors[0].1.contains("(+1)"), "{}", errors[0].1);
    assert!(!errors[0].1.contains("20.xmp"), "{}", errors[0].1);
    assert!(rig.env.log.contains(LogLevel::Warn, "20.xmp"));
}

#[test]
fn a_copy_keeps_a_set_made_while_it_ran() {
    let mut rig = Rig::with_three();
    rig.run_to_first_file(COPY_ACTION);
    let epoch = rig.env.vm.folder_load_epoch();
    let last = rig.paths[4].clone();
    rig.env.vm.select_photo(&last, epoch, SelectKind::Range);
    let chosen = rig.selected();
    assert!(chosen.contains(&"4.jpg".to_owned()), "{chosen:?}");

    rig.env.settle();

    assert!(rig.exists("Backup/2.jpg"), "the copy ran");
    assert_eq!(rig.selected(), chosen);
}

struct Unrated;

impl MetadataSource for Unrated {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, _photo: &str, _names: &LabelNames) -> XmpMeta {
        XmpMeta::default()
    }
}

struct IdleGate;

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

#[test]
fn what_failed_stays_selected_when_the_move_had_emptied_a_collection_view() {
    let mut rig = Rig::new();
    let file = rig.env.root.join("data").join("collections.json");
    let store = Arc::new(CollectionStore::new(Arc::new(PhysicalFileSystem), file));
    store.add(QUICK_COLLECTION, &rig.paths[..3]).expect("add");
    rig.env.vm.set_metadata_index(Arc::new(Unrated), Arc::new(IdleGate));
    rig.env.vm.set_collection_store(store);
    // Read the list, as a folder open does.
    rig.env.open(&rig.folder.clone());
    rig.env.settle();
    rig.env.vm.show_collection(Some(QUICK_COLLECTION.to_owned()));
    rig.env.settle();
    assert_eq!(rig.env.names(), ["0.jpg", "1.jpg", "2.jpg"]);
    rig.env.vm.select_all_shown();
    rig.env.settle();
    rig.run_to_first_file(MOVE_ACTION);
    for name in ["1.jpg", "2.jpg"] {
        std::fs::write(rig.path(name), b"changed since the question").expect("write");
    }

    rig.env.settle();

    assert_eq!(rig.env.vm.library_collection(), Some(QUICK_COLLECTION));
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg"]);
    assert_eq!(rig.selected(), ["1.jpg", "2.jpg"]);
}

#[test]
fn a_no_moves_nothing() {
    let mut rig = Rig::with_three();
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.run(MOVE_ACTION);

    assert_eq!(rig.env.names(), NAMES);
    assert!(!rig.exists("Sorted"));
    assert!(!rig.env.paths.journal_file.exists(), "no journal line");
    assert_eq!(rig.env.vm.selected_count(), 3);
    assert!(!rig.env.vm.is_file_action_in_progress());
}

#[test]
fn a_copy_leaves_the_list_and_the_undo_of_an_earlier_move_alone_and_says_so() {
    let mut rig = Rig::new();
    rig.run(MOVE_ACTION);
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);
    rig.select_to(2);
    rig.env.preload.clear_events();

    rig.run(COPY_ACTION);

    let asked = rig.confirmations();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].1, question(FileOperationType::Copy, 3, "Backup"));
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);
    for name in ["1.jpg", "2.jpg", "3.jpg"] {
        assert!(rig.exists(name), "{name}");
        assert!(rig.exists(&format!("Backup/{name}")), "{name}");
    }
    assert_eq!(rig.env.preload.count_of("cancel"), 0);
    assert_eq!(rig.env.vm.selected_count(), 0, "everything went");
    assert_eq!(
        rig.env.vm.status_text(),
        batch_texts::transfer_summary("en", FileOperationType::Copy, 3, 0, 0)
    );
    assert_eq!(rig.pending_undo(), None);

    rig.undo();

    assert_eq!(rig.env.vm.status_text(), batch_texts::nothing_to_undo("en"));
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);

    rig.undo();

    assert_eq!(rig.env.names(), NAMES, "the single move is undone");
    assert!(rig.exists("Backup/1.jpg"), "the copies stay");
}

#[test]
fn a_name_taken_at_the_destination_is_named_before_the_run_and_never_overwritten() {
    let mut rig = Rig::with_three();
    std::fs::create_dir_all(rig.path("Sorted")).expect("folder");
    std::fs::write(rig.path("Sorted/1.jpg"), b"another photo").expect("write");

    rig.run(MOVE_ACTION);

    let taken = ["1.jpg".to_owned()];
    assert_eq!(
        rig.confirmations()[0].1,
        batch_texts::confirm_transfer(
            "en",
            &TransferQuestion {
                operation: FileOperationType::Move,
                photos: 2,
                files: 2,
                folder: "Sorted",
                missing: 0,
                name_taken: &taken,
                same_name: &[],
                sidecars: false,
            }
        )
    );
    assert!(rig.confirmations()[0].1.contains("1.jpg"));
    assert_eq!(std::fs::read(rig.path("Sorted/1.jpg")).expect("read"), b"another photo");
    assert_eq!(rig.env.names(), ["1.jpg", "3.jpg", "4.jpg"]);
    assert!(rig.exists("1.jpg"));
}

#[test]
fn a_name_taken_after_the_question_fails_that_photo_and_selects_it_again() {
    let mut rig = Rig::with_three();
    let sorted = rig.path("Sorted");
    let folder = sorted.clone();
    *lock(&rig.env.dialog.on_confirm) = Some(Box::new(move || {
        std::fs::create_dir_all(&folder).expect("folder");
        for name in ["1.jpg", "2.jpg"] {
            std::fs::write(folder.join(name), b"another photo").expect("write");
        }
    }));

    rig.run(MOVE_ACTION);

    *lock(&rig.env.dialog.on_confirm) = None;
    for name in ["1.jpg", "2.jpg"] {
        assert_eq!(std::fs::read(sorted.join(name)).expect("read"), b"another photo");
        assert!(rig.exists(name), "{name}");
    }
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);
    assert_eq!(rig.selected(), ["1.jpg", "2.jpg"]);
    assert_eq!(
        rig.env.vm.status_text(),
        batch_texts::transfer_summary("en", FileOperationType::Move, 1, 2, 0)
    );
    assert_eq!(rig.errors().len(), 1, "one dialog");
    assert_eq!(rig.pending_undo(), Some(1));
}

#[test]
fn esc_between_files_keeps_the_rest_of_a_move_and_of_a_copy() {
    for (action, operation) in [
        (MOVE_ACTION, FileOperationType::Move),
        (COPY_ACTION, FileOperationType::Copy),
    ] {
        let mut rig = Rig::with_three();
        rig.run_to_first_file(action);

        assert!(rig.env.vm.cancel_batch());
        rig.env.settle();

        let folder = if operation == FileOperationType::Move {
            "Sorted"
        } else {
            "Backup"
        };
        assert!(rig.exists(&format!("{folder}/0.jpg")), "{operation:?}");
        assert!(!rig.exists(&format!("{folder}/1.jpg")), "{operation:?}");
        assert_eq!(rig.selected(), ["1.jpg", "2.jpg"], "{operation:?}");
        assert_eq!(
            rig.env.vm.status_text(),
            format!(
                "{} {}",
                batch_texts::transfer_summary("en", operation, 1, 0, 2),
                batch_texts::stop_reason("en", BatchStop::Cancelled)
            ),
            "{operation:?}"
        );
        assert!(!rig.env.vm.is_file_action_in_progress(), "{operation:?}");
    }
}

#[test]
fn move_to_picks_once_and_remembers_the_folder() {
    let mut rig = Rig::with_three();
    let target = rig.env.folder("target");
    *lock(&rig.env.picker.answer) = Some(target.clone());

    rig.env.vm.move_to_folder(false);
    rig.env.settle();

    assert_eq!(lock(&rig.env.picker.calls).len(), 1);
    assert_eq!(rig.confirmations().len(), 1);
    assert!(rig.confirmations()[0].1.contains("target"), "{:?}", rig.confirmations());
    for name in ["0.jpg", "1.jpg", "2.jpg"] {
        assert!(Path::new(&target).join(name).exists(), "{name}");
    }
    assert_eq!(rig.env.names(), ["3.jpg", "4.jpg"]);
    let remembered = rig.env.store.current().last_move_to_folder.clone();
    assert!(
        remembered.as_deref().is_some_and(|folder| folder.ends_with("target")),
        "{remembered:?}"
    );
}

#[test]
fn a_cancelled_or_unusable_folder_starts_nothing_and_frees_the_gate() {
    for photo_folder_picked in [false, true] {
        let mut rig = Rig::with_three();
        let answer = photo_folder_picked.then(|| rig.folder.clone());
        *lock(&rig.env.picker.answer) = answer;

        rig.env.vm.copy_to_folder(false);

        assert_eq!(rig.env.runner.count_of(WORKER), 0, "{photo_folder_picked}");
        assert_eq!(rig.confirmations(), Vec::new(), "{photo_folder_picked}");
        assert!(!rig.env.vm.is_file_action_in_progress(), "{photo_folder_picked}");
        assert_eq!(rig.env.vm.selected_count(), 3, "{photo_folder_picked}");
        if photo_folder_picked {
            let name = rig.env.text("action.copyToFolder.name");
            assert_eq!(
                rig.env.vm.status_text(),
                rig.env.text_with(
                    "status.moveCopyTo.sameFolder",
                    &[pr_l10n::template::LocArg::new("actionName", name)]
                )
            );
        }
    }
}

#[test]
fn a_configured_delete_takes_the_batch_delete_with_its_one_question() {
    let mut rig = Rig::with_three();

    rig.run(RECYCLE_ACTION);

    let asked = rig.confirmations();
    assert_eq!(asked.len(), 1, "the action's own confirmation is replaced");
    assert_eq!(asked[0].1, batch_texts::confirm_delete("en", 3, 3, 0, 0, false));
    assert_eq!(rig.env.bin.recycled().len(), 3);
    assert_eq!(rig.env.names(), ["3.jpg", "4.jpg"]);
    assert_eq!(rig.pending_undo(), Some(3));
}

#[test]
fn a_pair_and_its_sidecar_move_and_return_together() {
    let options = EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        carry_sidecars: true,
        ..EnvOptions::default()
    };
    let mut rig = Rig::with(options, &["1.cr3", "1.jpg", "2.jpg", "3.jpg"]);
    std::fs::write(rig.path("1.xmp"), b"<x/>").expect("sidecar");
    assert_eq!(rig.env.vm.catalog().count(), 3, "one capture and two photos");
    rig.select_to(1);

    rig.run(MOVE_ACTION);

    for name in ["1.cr3", "1.jpg", "1.xmp", "2.jpg"] {
        assert!(!rig.exists(name), "{name}");
        assert!(rig.exists(&format!("Sorted/{name}")), "{name}");
    }
    assert_eq!(rig.env.names(), ["3.jpg"]);

    rig.undo();

    for name in ["1.cr3", "1.jpg", "1.xmp", "2.jpg"] {
        assert!(rig.exists(name), "{name}");
    }
    assert_eq!(rig.env.vm.catalog().count(), 3);
    let grouped = rig
        .env
        .vm
        .catalog()
        .find(&rig.paths[0])
        .is_some_and(|entry| entry.capture_group.is_some());
    assert!(grouped, "one pair entry");
}

#[test]
fn collections_follow_a_batch_move_and_are_read_again_after_it_and_its_undo() {
    let mut rig = Rig::new();
    let store = Arc::new(CollectionStore::new(
        Arc::new(PhysicalFileSystem),
        rig.env.root.join("data").join("collections.json"),
    ));
    store.add(QUICK_COLLECTION, &rig.paths[..2]).expect("add");
    rig.env.vm.set_collection_store(Arc::clone(&store));
    // The members are read when a folder opens.
    let folder = rig.folder.clone();
    rig.env.open(&folder);
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.settle();
    rig.select_to(2);
    let in_folder = |rig: &Rig| rig.env.vm.collection_list().expect("a list").items[0].in_folder;
    assert_eq!(in_folder(&rig), 2);
    // Another window adds a photo: only reading the store again shows it.
    store.add(QUICK_COLLECTION, &rig.paths[3..4]).expect("add");

    rig.run(MOVE_ACTION);

    let members = store.load().expect("load")[0].members.clone();
    assert_eq!(members.len(), 3);
    assert_eq!(
        members.iter().filter(|member| member.contains("Sorted")).count(),
        2,
        "{members:?}"
    );
    assert_eq!(in_folder(&rig), 1);
    store.add(QUICK_COLLECTION, &rig.paths[4..5]).expect("add");

    rig.undo();

    assert_eq!(in_folder(&rig), 4);
}

#[test]
fn one_photo_is_named_in_the_singular() {
    assert_eq!(
        batch_texts::confirm_delete("en", 1, 1, 0, 0, true),
        "Move 1 photo (1 file) to the Recycle Bin?\nIts sidecar files go with it.\n\n\
         Ctrl+Z brings it back while the app stays open."
    );
    assert_eq!(
        batch_texts::confirm_undo("en", 1),
        "Bring back 1 deleted photo from the Recycle Bin?"
    );
    assert_eq!(batch_texts::undo_summary("en", 1, 1), "Restored 1 of 1 photo.");
    assert_eq!(
        batch_texts::confirm_undo_move("en", 1),
        "Move 1 photo back to where it came from?"
    );
    assert_eq!(
        question(FileOperationType::Move, 1, "Sorted"),
        "Move 1 photo (1 file) to this folder?\nSorted\n\nCtrl+Z moves it back while the app stays open."
    );
    assert_eq!(
        question(FileOperationType::Copy, 2, "Backup"),
        "Copy 2 photos (2 files) to this folder?\nBackup\n\nCtrl+Z does not undo a copy."
    );
}

/// The library with the folder of the photos as its root, indexed; connected to the view model.
fn connect_library(rig: &mut Rig) -> Arc<LibraryStore> {
    let data = PathBuf::from(rig.env.folder("library-data"));
    let store = Arc::new(LibraryStore::new(
        Arc::new(PhysicalFileSystem),
        Arc::new(RecordingLog::new()),
        data.join("library.json"),
        data.join("library-index"),
    ));
    store.add_root(&rig.folder).expect("root");
    let shard = Shard {
        folder: rig.folder.clone(),
        marks: SettingsMarks::default(),
        stale: Staleness::default(),
        changes: 0,
        photos: NAMES
            .iter()
            .map(|name| PhotoRecord::unread((*name).to_owned(), None))
            .collect(),
    };
    store.write_shard(&shard).expect("shard");
    rig.env
        .vm
        .set_library_follow(Arc::new(LibraryFollow::new(Arc::clone(&store))));
    store
}

fn indexed(store: &LibraryStore, folder: &str) -> Vec<String> {
    let shard = store.read_shard(folder).expect("read").expect("indexed");
    shard.photos.iter().map(|record| record.name().to_owned()).collect()
}

#[test]
fn a_cancelled_move_writes_the_moved_record_into_the_library_index() {
    let mut rig = Rig::with_three();
    let store = connect_library(&mut rig);
    rig.run_to_first_file(MOVE_ACTION);

    assert!(rig.env.vm.cancel_batch());
    rig.env.settle();

    assert_eq!(indexed(&store, &rig.folder), ["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);
    let sorted = rig.path("Sorted").to_string_lossy().into_owned();
    assert_eq!(indexed(&store, &sorted), ["0.jpg"]);
    let source = store.read_shard(&rig.folder).expect("read").expect("indexed");
    assert!(!source.needs_update());
}

#[test]
fn a_window_close_waits_for_the_library_index() {
    let mut rig = Rig::new();
    let store = connect_library(&mut rig);
    rig.run(MOVE_ACTION);
    assert_eq!(indexed(&store, &rig.folder).len(), 5, "one action writes no record");
    assert!(rig.env.vm.defer_close_for_file_action());

    let closed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&closed);
    assert!(
        !rig.env
            .vm
            .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)))
    );
    rig.env.settle();

    assert!(closed.load(Ordering::SeqCst));
    assert_eq!(indexed(&store, &rig.folder).len(), 4);
}

#[test]
fn a_move_and_its_undo_leave_the_library_folder_fresh_after_another_folder_opens() {
    let mut rig = Rig::new();
    let store = connect_library(&mut rig);
    rig.run(MOVE_ACTION);
    rig.undo();
    let (other, _) = rig.env.images("other", &["x.jpg"]);
    rig.env.open(&other);
    rig.env.settle();

    assert_eq!(indexed(&store, &rig.folder), NAMES);
    let source = store.read_shard(&rig.folder).expect("read").expect("indexed");
    assert!(!source.needs_update());
}

#[test]
fn the_undo_of_a_batch_move_writes_the_records_back() {
    let mut rig = Rig::with_three();
    let store = connect_library(&mut rig);
    rig.run(MOVE_ACTION);
    assert_eq!(indexed(&store, &rig.folder), ["3.jpg", "4.jpg"]);

    rig.undo();

    assert_eq!(indexed(&store, &rig.folder), NAMES);
}
