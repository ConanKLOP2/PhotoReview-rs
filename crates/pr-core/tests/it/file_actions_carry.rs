//! Move and Copy carry the `.xmp`/`.acr` sidecars, and Undo of such a Move (`docs/LIGHTROOM-PLAN.md` R4a, Rust-only: no
//! C# test to port). Real files under a [`TempRoot`]; the Recycle Bin is a fake that is never asked (AGENTS.md).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use pr_core::abstractions::{Clock, FileSystem, RecycleBin};
use pr_core::app_paths::AppPaths;
use pr_core::catalog::types::CaptureGroup;
use pr_core::file_actions::companion_texts::report_notice;
use pr_core::file_actions::journal::OperationJournal;
use pr_core::file_actions::journal_line::JournalEntry;
use pr_core::file_actions::rename::RenameRequest;
use pr_core::file_actions::service::FileActionService;
use pr_core::file_actions::types::{CaptureGroupActionRequest, FileActionRequest, FileActionResult};
use pr_core::file_actions::undo::{EnglishUndoTexts, MoveOverride, UndoService};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::model::{FileOperationType, JournalState};
use pr_core::sync::CancelToken;
use pr_test_support::{FakeClock, FakeFileSystem, FakeRecycleBin, FsOp, HookFileSystem, TempRoot};

struct Env {
    root: TempRoot,
    fs: Arc<dyn FileSystem>,
    journal: Arc<OperationJournal>,
    bin: Arc<dyn RecycleBin>,
}

impl Env {
    fn new(label: &str) -> Self {
        let root = TempRoot::new(label);
        let fs: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
        let paths = AppPaths::new(&root.join("appdata"), None, false);
        let journal = Arc::new(OperationJournal::new(&paths, fs.clone(), clock));
        let bin: Arc<dyn RecycleBin> = Arc::new(FakeRecycleBin::new(Arc::new(FakeFileSystem::new())));
        Self { root, fs, journal, bin }
    }

    fn path(&self, relative: &str) -> String {
        self.root.join(relative).to_string_lossy().into_owned()
    }

    fn add(&self, relative: &str, content: &str) {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create folder");
        std::fs::write(path, content).expect("write file");
    }

    fn read(&self, relative: &str) -> Option<String> {
        std::fs::read_to_string(self.root.join(relative)).ok()
    }

    fn files(&self, relative: &str) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.root.join(relative)) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .map(|entry| entry.expect("entry"))
            .filter(|entry| entry.path().is_file())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort_unstable();
        names
    }

    fn plain_service(&self) -> FileActionService {
        FileActionService::new(
            self.journal.clone(),
            self.fs.clone(),
            Arc::new(FakeClock::new()),
            self.bin.clone(),
        )
    }

    fn service(&self) -> FileActionService {
        self.plain_service().with_carry_sidecars(Arc::new(|| true))
    }

    fn undo(&self) -> UndoService {
        UndoService::new(
            self.journal.clone(),
            self.fs.clone(),
            self.bin.clone(),
            Arc::new(EnglishUndoTexts),
        )
    }

    fn request(&self, source: &str, operation: FileOperationType) -> FileActionRequest {
        let mut request = FileActionRequest::new(self.path(source), operation);
        request.destination = Some("Sorted".to_owned());
        request
    }

    fn run(&self, service: &FileActionService, source: &str, operation: FileOperationType) -> FileActionResult {
        service.execute(&self.request(source, operation), &CancelToken::none())
    }

    fn entries(&self) -> Vec<JournalEntry> {
        let mut entries = Vec::new();
        self.journal
            .read_entries(&mut |entry| entries.push(entry))
            .expect("read journal");
        entries
    }

    /// File names of the sources of a journal line's manifest.
    fn manifest(entry: &JournalEntry) -> Vec<String> {
        entry
            .group_members
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|member| {
                Path::new(&member.source)
                    .file_name()
                    .expect("name")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    /// A RAW with its base sidecar, `.acr` and qualified sidecar.
    fn raw_with_sidecars(&self) {
        self.add("IMG_1.cr2", "raw");
        self.add("IMG_1.xmp", "rating 1");
        self.add("IMG_1.acr", "develop");
        self.add("IMG_1.cr2.xmp", "qualified");
    }
}

const ALL_FOUR: [&str; 4] = ["IMG_1.acr", "IMG_1.cr2", "IMG_1.cr2.xmp", "IMG_1.xmp"];

fn note_names(paths: &[String]) -> Vec<String> {
    paths
        .iter()
        .map(|path| {
            Path::new(path)
                .file_name()
                .expect("name")
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

// Move and Copy

#[test]
fn execute_move_with_carrying_takes_every_sidecar_as_one_manifest_line() {
    let env = Env::new("carry-move");
    env.raw_with_sidecars();

    let result = env.run(&env.service(), "IMG_1.cr2", FileOperationType::Move);

    assert!(result.succeeded, "{:?}", result.error);
    assert_eq!(
        result.destination_path.as_deref(),
        Some(env.path(r"Sorted\IMG_1.cr2").as_str())
    );
    assert_eq!(result.size, 3);
    assert_eq!(env.files("Sorted"), ALL_FOUR);
    assert!(env.files("").is_empty());
    let report = result.companions.expect("report");
    assert_eq!(report.members.len(), 4);
    assert!(report.left_behind.is_empty() && report.already_there.is_empty());

    let entries = env.entries();
    assert_eq!(
        entries.iter().map(|e| e.state).collect::<Vec<_>>(),
        [JournalState::Prepared, JournalState::Committed]
    );
    assert_eq!(
        Env::manifest(&entries[0]),
        ["IMG_1.cr2", "IMG_1.xmp", "IMG_1.acr", "IMG_1.cr2.xmp"]
    );
    assert_eq!(entries[0].source, env.path("IMG_1.cr2"));
    assert!(entries[0].group_id.is_some());
}

#[test]
fn execute_copy_with_carrying_copies_the_sidecars_and_undo_never_deletes_a_changed_one() {
    let env = Env::new("carry-copy");
    env.raw_with_sidecars();
    let service = env.service();
    let mut undo = env.undo();

    let result = env.run(&service, "IMG_1.cr2", FileOperationType::Copy);
    undo.register(&result);
    env.add(r"Sorted\IMG_1.xmp", "edited in the copy");

    assert!(result.succeeded, "{:?}", result.error);
    assert_eq!(env.files(""), ALL_FOUR);
    assert_eq!(env.files("Sorted"), ALL_FOUR);
    // A Copy has no undo (as in C#), so nothing can delete the edited sidecar.
    assert!(!undo.has_last_undo_action());
    assert!(!undo.undo_last().succeeded);
    assert_eq!(env.read(r"Sorted\IMG_1.xmp").as_deref(), Some("edited in the copy"));
    assert_eq!(env.files("Sorted"), ALL_FOUR);
}

#[test]
fn execute_with_carrying_off_leaves_the_sidecars_and_writes_a_plain_line() {
    for service_of in [
        |env: &Env| env.plain_service(),
        |env: &Env| env.plain_service().with_carry_sidecars(Arc::new(|| false)),
    ] {
        let env = Env::new("carry-off");
        env.raw_with_sidecars();

        let result = env.run(&service_of(&env), "IMG_1.cr2", FileOperationType::Move);

        assert!(result.succeeded, "{:?}", result.error);
        assert!(result.companions.is_none());
        assert_eq!(env.files("Sorted"), ["IMG_1.cr2"]);
        assert_eq!(env.files(""), ["IMG_1.acr", "IMG_1.cr2.xmp", "IMG_1.xmp"]);
        for entry in env.entries() {
            assert_eq!((entry.group_id, entry.group_members), (None, None));
        }
    }
}

#[test]
fn execute_with_carrying_on_and_no_sidecar_writes_a_plain_line() {
    let env = Env::new("carry-none");
    env.add("IMG_1.cr2", "raw");

    let result = env.run(&env.service(), "IMG_1.cr2", FileOperationType::Move);

    assert!(result.succeeded, "{:?}", result.error);
    assert!(result.companions.is_none());
    for entry in env.entries() {
        assert_eq!((entry.group_id, entry.group_members), (None, None));
    }
}

#[test]
fn execute_move_of_one_of_two_raws_leaves_the_shared_sidecar_and_says_so() {
    let env = Env::new("carry-shared");
    env.add("IMG_1.cr2", "raw");
    env.add("IMG_1.dng", "raw 2");
    env.add("IMG_1.xmp", "shared");

    let result = env.run(&env.service(), "IMG_1.cr2", FileOperationType::Move);

    assert!(result.succeeded, "{:?}", result.error);
    let report = result.companions.expect("report");
    assert!(report.members.is_empty());
    assert_eq!(note_names(&report.left_behind), ["IMG_1.xmp"]);
    assert_eq!(env.files("Sorted"), ["IMG_1.cr2"]);
    assert_eq!(env.read("IMG_1.xmp").as_deref(), Some("shared"));
    assert!(env.entries()[0].group_members.is_none());
}

#[test]
fn execute_move_of_a_jpeg_beside_a_raw_leaves_the_raws_sidecar() {
    let env = Env::new("carry-jpeg");
    env.add("IMG_1.cr2", "raw");
    env.add("IMG_1.jpg", "jpg");
    env.add("IMG_1.xmp", "raw's");

    let result = env.run(&env.service(), "IMG_1.jpg", FileOperationType::Move);

    assert!(result.succeeded, "{:?}", result.error);
    assert!(result.companions.is_none());
    assert_eq!(env.files("Sorted"), ["IMG_1.jpg"]);
    assert_eq!(env.read("IMG_1.xmp").as_deref(), Some("raw's"));
}

#[test]
fn execute_skips_an_identical_sidecar_and_keeps_the_source_one() {
    for operation in [FileOperationType::Move, FileOperationType::Copy] {
        let env = Env::new("carry-identical");
        env.add("IMG_1.cr2", "raw");
        env.add("IMG_1.xmp", "same");
        env.add("IMG_1.acr", "develop");
        env.add(r"Sorted\IMG_1.xmp", "same");

        let result = env.run(&env.service(), "IMG_1.cr2", operation);

        assert!(result.succeeded, "{operation:?}: {:?}", result.error);
        let report = result.companions.expect("report");
        assert_eq!(note_names(&report.already_there), ["IMG_1.xmp"]);
        assert_eq!(report.members.len(), 2, "photo and .acr");
        assert_eq!(env.read("IMG_1.xmp").as_deref(), Some("same"));
        assert_eq!(env.files("Sorted"), ["IMG_1.acr", "IMG_1.cr2", "IMG_1.xmp"]);
    }
}

#[test]
fn execute_with_only_identical_sidecars_runs_the_plain_action_and_reports_them() {
    let env = Env::new("carry-only-identical");
    env.add("IMG_1.cr2", "raw");
    env.add("IMG_1.xmp", "same");
    env.add(r"Sorted\IMG_1.xmp", "same");

    let result = env.run(&env.service(), "IMG_1.cr2", FileOperationType::Move);

    assert!(result.succeeded, "{:?}", result.error);
    let report = result.companions.expect("report");
    assert!(report.members.is_empty());
    assert_eq!(note_names(&report.already_there), ["IMG_1.xmp"]);
    assert!(env.entries()[0].group_members.is_none());
}

#[test]
fn execute_stops_on_a_different_sidecar_at_the_destination_and_changes_nothing() {
    // "other" differs in length from "same!", "SAME!" only in content.
    for existing in ["other", "a much longer sidecar", "SAME!"] {
        for operation in [FileOperationType::Move, FileOperationType::Copy] {
            let env = Env::new("carry-different");
            env.add("IMG_1.cr2", "raw");
            env.add("IMG_1.xmp", "same!");
            env.add(r"Sorted\IMG_1.xmp", existing);

            let result = env.run(&env.service(), "IMG_1.cr2", operation);

            assert!(!result.succeeded, "{operation:?} {existing}");
            let error = result.error.expect("message");
            assert!(error.contains("different sidecar"), "{error}");
            assert!(error.contains("IMG_1.xmp"), "{error}");
            assert_eq!(env.files(""), ["IMG_1.cr2", "IMG_1.xmp"]);
            assert_eq!(env.files("Sorted"), ["IMG_1.xmp"]);
            assert_eq!(env.read(r"Sorted\IMG_1.xmp").as_deref(), Some(existing));
            assert!(env.entries().is_empty(), "nothing was journaled");
        }
    }
}

#[test]
fn execute_rolls_the_photo_back_when_a_sidecar_cannot_follow() {
    // Copy is the next test: the real file system here has no copy identities, so it would keep its copies.
    let operation = FileOperationType::Move;
    let env = Env::new("carry-rollback");
    env.raw_with_sidecars();
    // A FOLDER at the second sidecar's destination: the photo and the first sidecar go, the second one fails.
    std::fs::create_dir_all(env.root.join(r"Sorted\IMG_1.acr")).expect("blocker");

    let result = env.run(&env.service(), "IMG_1.cr2", operation);

    assert!(!result.succeeded, "{operation:?}");
    assert!(!result.source_removed);
    assert!(!result.rollback_incomplete, "{operation:?}");
    assert!(result.companions.is_none());
    assert_eq!(env.files(""), ALL_FOUR, "{operation:?}");
    assert!(env.files("Sorted").is_empty(), "{operation:?}");
    assert_eq!(
        env.entries().last().map(|e| e.state),
        Some(JournalState::Dismissed),
        "{operation:?}: fully rolled back"
    );
}

#[test]
fn execute_copy_removes_its_copies_when_a_sidecar_cannot_follow() {
    let env = Env::new("carry-rollback-copy");
    let disk = Arc::new(FakeFileSystem::new());
    for name in ["IMG_1.cr2", "IMG_1.xmp", "IMG_1.acr"] {
        disk.add_file(env.path(name), b"bytes");
    }
    let hooks = Arc::new(HookFileSystem::new(disk.clone()));
    hooks.set_copy_hook(Some(Arc::new(|from: &Path, _: &Path| {
        from.extension()
            .is_some_and(|e| e == "acr")
            .then(|| io::Error::other("sidecar refused"))
    })));
    let service = FileActionService::new(env.journal.clone(), hooks, Arc::new(FakeClock::new()), env.bin.clone())
        .with_carry_sidecars(Arc::new(|| true));

    let result = service.execute(&env.request("IMG_1.cr2", FileOperationType::Copy), &CancelToken::none());

    assert!(!result.succeeded);
    assert!(!result.rollback_incomplete);
    for name in ["IMG_1.cr2", "IMG_1.xmp", "IMG_1.acr"] {
        assert!(disk.file_content(env.path(name)).is_some(), "{name} stays");
        assert!(
            disk.file_content(env.root.join("Sorted").join(name)).is_none(),
            "{name}"
        );
    }
    assert_eq!(env.entries().last().map(|e| e.state), Some(JournalState::Dismissed));
}

#[test]
fn execute_move_that_cannot_put_the_photo_back_reports_the_source_removed() {
    let env = Env::new("carry-stuck");
    env.add("IMG_1.cr2", "raw");
    env.add("IMG_1.xmp", "x");
    let moved_photo = env.root.join(r"Sorted\IMG_1.cr2");
    let mover: MoveOverride = Arc::new(move |from: &Path, to: &Path| {
        if from.extension().is_some_and(|e| e == "xmp") {
            // Another program rewrites the moved photo, so it is no longer ours to move back.
            std::fs::write(&moved_photo, "someone else's bytes")?;
            return Err(io::Error::other("sidecar refused"));
        }
        std::fs::rename(from, to)
    });

    let result = env.run(
        &env.service().with_move_override(mover),
        "IMG_1.cr2",
        FileOperationType::Move,
    );

    assert!(!result.succeeded);
    assert!(result.source_removed);
    assert!(result.rollback_incomplete);
    let error = result.error.expect("message");
    assert!(
        error.contains("sidecar refused") && error.contains("check Recovery"),
        "{error}"
    );
    assert!(error.contains("Now in the destination folder: IMG_1.cr2."), "{error}");
    assert!(error.contains("Still in the source folder: IMG_1.xmp."), "{error}");
    assert_eq!(env.entries().last().map(|e| e.state), Some(JournalState::Failed));
}

#[test]
fn execute_stops_before_anything_when_the_sidecars_cannot_be_looked_up() {
    for (op, faulted, kind) in [
        (FsOp::EnumerateFiles, r"C:\shots", io::ErrorKind::PermissionDenied),
        (FsOp::Stat, r"C:\shots\IMG_1.xmp", io::ErrorKind::PermissionDenied),
    ] {
        let disk = Arc::new(FakeFileSystem::new());
        disk.add_file(r"C:\shots\IMG_1.cr2", b"raw");
        disk.add_file(r"C:\shots\IMG_1.xmp", b"x");
        disk.fail(op, faulted, kind);
        let paths = AppPaths::new(Path::new(r"C:\data"), None, false);
        let fs: Arc<dyn FileSystem> = disk.clone();
        let journal = Arc::new(OperationJournal::new(&paths, fs.clone(), Arc::new(FakeClock::new())));
        let service = FileActionService::new(
            journal,
            fs,
            Arc::new(FakeClock::new()),
            Arc::new(FakeRecycleBin::new(disk.clone())),
        )
        .with_carry_sidecars(Arc::new(|| true));
        let mut request = FileActionRequest::new(r"C:\shots\IMG_1.cr2", FileOperationType::Move);
        request.destination = Some("Sorted".to_owned());

        let result = service.execute(&request, &CancelToken::none());

        assert!(!result.succeeded, "{op:?}");
        assert!(disk.file_exists(Path::new(r"C:\shots\IMG_1.cr2")), "{op:?}");
        assert!(!disk.directory_exists(Path::new(r"C:\shots\Sorted")), "{op:?}");
    }
}

#[test]
fn execute_stops_when_a_listed_sidecar_cannot_be_inspected() {
    let env = Env::new("carry-unreadable");
    env.add("IMG_1.cr2", "raw");
    env.add("IMG_1.xmp", "x");
    // The real file system answers `Ok(None)` for a file it cannot inspect; a hook stands in for that by removing the
    // sidecar between the listing and the stat.
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(env.path("IMG_1.cr2"), b"raw");
    disk.add_file(env.path("IMG_1.xmp"), b"x");
    let hooks = Arc::new(HookFileSystem::new(disk.clone()));
    let inner = disk.clone();
    let gone: PathBuf = env.root.join("IMG_1.xmp");
    hooks.set_stat_hook(Some(Arc::new(move |path: &Path| {
        if path == gone {
            return inner.delete(&gone).err();
        }
        None
    })));
    let service = FileActionService::new(env.journal.clone(), hooks, Arc::new(FakeClock::new()), env.bin.clone())
        .with_carry_sidecars(Arc::new(|| true));

    let result = service.execute(&env.request("IMG_1.cr2", FileOperationType::Move), &CancelToken::none());

    assert!(!result.succeeded);
    let error = result.error.expect("message");
    assert!(error.contains("cannot be read"), "{error}");
    assert!(disk.file_exists(Path::new(&env.path("IMG_1.cr2"))));
}

#[test]
fn rename_with_carrying_off_leaves_the_sidecars_alone() {
    let env = Env::new("carry-rename");
    env.add("IMG_1.cr2", "raw");
    env.add("IMG_1.xmp", "x");

    let renamed = env.plain_service().rename(
        &RenameRequest {
            source: env.path("IMG_1.cr2"),
            new_file_name: "IMG_2.cr2".to_owned(),
        },
        &CancelToken::none(),
    );

    assert!(renamed.succeeded, "{:?}", renamed.error);
    assert!(renamed.companions.is_none());
    assert_eq!(env.files(""), ["IMG_1.xmp", "IMG_2.cr2"]);
}

#[test]
fn execute_move_on_the_real_disk_leaves_another_images_qualified_sidecar() {
    // `IMG_1.cr2.xmp` is the RAW's, not the base sidecar of the JPEG `IMG_1.cr2.jpg`: the folder listing of the exact name
    // `IMG_1.cr2` decides.
    let env = Env::new("carry-double-extension");
    env.add("IMG_1.cr2", "raw");
    env.add("IMG_1.cr2.xmp", "raw's");
    env.add("IMG_1.cr2.jpg", "jpg");

    let result = env.run(&env.service(), "IMG_1.cr2.jpg", FileOperationType::Move);

    assert!(result.succeeded, "{:?}", result.error);
    assert_eq!(env.files("Sorted"), ["IMG_1.cr2.jpg"]);
    assert_eq!(env.files(""), ["IMG_1.cr2", "IMG_1.cr2.xmp"]);
}

// Undo of a Move

fn moved(env: &Env) -> UndoService {
    env.raw_with_sidecars();
    let mut undo = env.undo();
    let result = env.run(&env.service(), "IMG_1.cr2", FileOperationType::Move);
    assert!(result.succeeded, "{:?}", result.error);
    undo.register(&result);
    undo
}

#[test]
fn undo_last_returns_the_photo_and_its_edited_sidecar() {
    let env = Env::new("undo-edited");
    let mut undo = moved(&env);
    env.add(r"Sorted\IMG_1.xmp", "rating 5, edited after the move");

    let result = undo.undo_last();

    assert!(result.succeeded, "{:?}", result.error_message);
    assert_eq!(result.error_message, None);
    assert_eq!(result.restored_paths.map(|p| p.len()), Some(4));
    assert_eq!(env.files(""), ALL_FOUR);
    assert!(env.files("Sorted").is_empty());
    assert_eq!(
        env.read("IMG_1.xmp").as_deref(),
        Some("rating 5, edited after the move")
    );
    assert!(!undo.has_last_undo_action());
}

#[test]
fn undo_last_with_the_sidecars_old_place_taken_returns_the_photo_and_reports_it() {
    let env = Env::new("undo-taken");
    let mut undo = moved(&env);
    env.add("IMG_1.xmp", "a newer one");

    let result = undo.undo_last();

    assert!(result.succeeded, "{:?}", result.error_message);
    let note = result.error_message.expect("note");
    assert!(
        note.contains("IMG_1.xmp") && note.contains("could not be returned"),
        "{note}"
    );
    assert_eq!(
        note_names(&result.restored_paths.expect("paths")),
        ["IMG_1.cr2", "IMG_1.acr", "IMG_1.cr2.xmp"]
    );
    assert_eq!(env.read("IMG_1.xmp").as_deref(), Some("a newer one"));
    assert_eq!(env.read(r"Sorted\IMG_1.xmp").as_deref(), Some("rating 1"));
    assert_eq!(env.files("Sorted"), ["IMG_1.xmp"]);
    assert!(!undo.has_last_undo_action());
    // The sidecar that stayed is not part of the journaled undo.
    let undo_line = env
        .entries()
        .into_iter()
        .find(|e| e.undo == Some(true))
        .expect("undo line");
    assert_eq!(Env::manifest(&undo_line), ["IMG_1.cr2", "IMG_1.acr", "IMG_1.cr2.xmp"]);
}

#[test]
fn undo_last_with_a_moved_sidecar_gone_returns_the_photo_and_reports_it() {
    let env = Env::new("undo-gone");
    let mut undo = moved(&env);
    std::fs::remove_file(env.root.join(r"Sorted\IMG_1.acr")).expect("delete");

    let result = undo.undo_last();

    assert!(result.succeeded, "{:?}", result.error_message);
    assert!(result.error_message.expect("note").contains("IMG_1.acr"));
    assert_eq!(env.files(""), ["IMG_1.cr2", "IMG_1.cr2.xmp", "IMG_1.xmp"]);
}

#[test]
fn undo_last_counts_a_sidecar_already_back_as_restored() {
    let env = Env::new("undo-by-hand");
    let mut undo = moved(&env);
    std::fs::rename(env.root.join(r"Sorted\IMG_1.acr"), env.root.join("IMG_1.acr")).expect("by hand");

    let result = undo.undo_last();

    assert!(result.succeeded, "{:?}", result.error_message);
    assert_eq!(result.error_message, None);
    assert_eq!(result.restored_paths.map(|p| p.len()), Some(4));
}

#[test]
fn undo_last_still_refuses_a_changed_photo_and_moves_nothing() {
    let env = Env::new("undo-photo-changed");
    let mut undo = moved(&env);
    env.add(r"Sorted\IMG_1.cr2", "not the same photo");

    let result = undo.undo_last();

    assert!(!result.succeeded);
    assert!(undo.has_last_undo_action(), "the photo is still there: keep the entry");
    assert_eq!(env.files("Sorted"), ALL_FOUR);
    assert!(env.files("").is_empty());
}

#[test]
fn undo_last_retries_a_sidecar_that_failed_to_move_back() {
    let env = Env::new("undo-retry");
    env.raw_with_sidecars();
    let fail = Arc::new(AtomicBool::new(true));
    let armed = Arc::clone(&fail);
    let mover: MoveOverride = Arc::new(move |from: &Path, to: &Path| {
        if from.extension().is_some_and(|e| e == "acr") && armed.swap(false, Ordering::SeqCst) {
            return Err(io::Error::other("sharing violation"));
        }
        std::fs::rename(from, to)
    });
    let mut undo = env.undo().with_move_override(mover);
    let result = env.run(&env.service(), "IMG_1.cr2", FileOperationType::Move);
    undo.register(&result);
    // Edited before the first try, which returns it before the `.acr` fails: the retry must not call it missing.
    env.add(r"Sorted\IMG_1.xmp", "rating 4, edited");

    let first = undo.undo_last();
    assert!(!first.succeeded);
    assert!(env.read("IMG_1.cr2").is_some(), "the photo is already back");
    assert!(undo.has_last_undo_action());

    let second = undo.undo_last();
    assert!(second.succeeded, "{:?}", second.error_message);
    assert_eq!(second.error_message, None);
    assert_eq!(second.restored_paths.map(|p| p.len()), Some(4));
    assert_eq!(env.files(""), ALL_FOUR);
}

// Capture groups (RAW + JPEG)

fn group_of(env: &Env, operation: FileOperationType) -> CaptureGroupActionRequest {
    let group = CaptureGroup::new(
        env.path("IMG_1.jpg"),
        env.path("IMG_1.cr2"),
        Some(env.path("IMG_1.xmp")),
    )
    .expect("group");
    let mut request = CaptureGroupActionRequest::new(group, operation);
    request.destination = Some("Sorted".to_owned());
    request
}

fn capture(env: &Env) {
    env.add("IMG_1.jpg", "jpg");
    env.add("IMG_1.cr2", "raw");
    env.add("IMG_1.xmp", "rating 1");
    env.add("IMG_1.acr", "develop");
    env.add("IMG_1.jpg.xmp", "jpg's own");
}

const CAPTURE: [&str; 5] = ["IMG_1.acr", "IMG_1.cr2", "IMG_1.jpg", "IMG_1.jpg.xmp", "IMG_1.xmp"];

#[test]
fn execute_group_with_carrying_takes_the_sidecars_the_group_does_not_list() {
    for operation in [FileOperationType::Move, FileOperationType::Copy] {
        let env = Env::new("group-carry");
        capture(&env);

        let result = env
            .service()
            .execute_group(&group_of(&env, operation), &CancelToken::none());

        assert!(result.succeeded, "{operation:?}: {:?}", result.error);
        assert_eq!(env.files("Sorted"), CAPTURE);
        assert_eq!(result.members.len(), 5);
        let report = result.companions.expect("report");
        assert!(report.left_behind.is_empty(), "{:?}", report.left_behind);
    }
}

#[test]
fn execute_group_with_carrying_off_moves_only_the_listed_files() {
    let env = Env::new("group-off");
    capture(&env);

    let result = env
        .plain_service()
        .execute_group(&group_of(&env, FileOperationType::Move), &CancelToken::none());

    assert!(result.succeeded, "{:?}", result.error);
    assert!(result.companions.is_none());
    assert_eq!(env.files("Sorted"), ["IMG_1.cr2", "IMG_1.jpg", "IMG_1.xmp"]);
    assert_eq!(env.files(""), ["IMG_1.acr", "IMG_1.jpg.xmp"]);
}

#[test]
fn execute_group_skips_identical_sidecars_and_stops_on_a_different_one() {
    let env = Env::new("group-identical");
    capture(&env);
    env.add(r"Sorted\IMG_1.xmp", "rating 1");
    env.add(r"Sorted\IMG_1.acr", "develop");

    let result = env
        .service()
        .execute_group(&group_of(&env, FileOperationType::Move), &CancelToken::none());

    assert!(result.succeeded, "{:?}", result.error);
    let report = result.companions.expect("report");
    assert_eq!(note_names(&report.already_there), ["IMG_1.xmp", "IMG_1.acr"]);
    assert_eq!(env.files(""), ["IMG_1.acr", "IMG_1.xmp"]);

    for blocked in ["IMG_1.xmp", "IMG_1.acr"] {
        let env = Env::new("group-different");
        capture(&env);
        env.add(&format!(r"Sorted\{blocked}"), "something else");

        let result = env
            .service()
            .execute_group(&group_of(&env, FileOperationType::Move), &CancelToken::none());

        assert!(!result.succeeded, "{blocked}");
        assert!(
            result.error.expect("message").contains("different sidecar"),
            "{blocked}"
        );
        assert_eq!(env.files(""), CAPTURE, "{blocked}");
        assert!(env.entries().is_empty(), "{blocked}");
    }
}

#[test]
fn execute_group_stops_on_an_identical_photo_or_on_any_sidecar_with_carrying_off() {
    // Only a SIDECAR is skipped when identical, and only with carrying on.
    for (carrying, existing, content) in [(true, "IMG_1.jpg", "jpg"), (false, "IMG_1.xmp", "rating 1")] {
        let env = Env::new("group-identical-stop");
        capture(&env);
        env.add(&format!(r"Sorted\{existing}"), content);
        let service = if carrying { env.service() } else { env.plain_service() };

        let result = service.execute_group(&group_of(&env, FileOperationType::Move), &CancelToken::none());

        assert!(!result.succeeded, "{existing}");
        assert!(result.error.expect("message").contains("already exists"), "{existing}");
        assert_eq!(env.files(""), CAPTURE, "{existing}");
    }
}

#[test]
fn execute_group_leaves_a_shared_sidecar_the_group_does_not_list_and_says_so() {
    let env = Env::new("group-shared");
    capture(&env);
    env.add("IMG_1.dng", "a second raw");

    let result = env
        .service()
        .execute_group(&group_of(&env, FileOperationType::Move), &CancelToken::none());

    assert!(result.succeeded, "{:?}", result.error);
    // The listed `.xmp` and the unlisted `.acr` belong to the second RAW too.
    assert_eq!(
        note_names(&result.companions.expect("report").left_behind),
        ["IMG_1.xmp", "IMG_1.acr"]
    );
    assert_eq!(env.files(""), ["IMG_1.acr", "IMG_1.dng", "IMG_1.xmp"]);
}

#[test]
fn execute_group_keeps_a_listed_sidecar_shared_with_an_unopenable_raw() {
    for operation in [FileOperationType::Move, FileOperationType::Copy] {
        // A different file under that name at the destination does not matter: the sidecar does not go there.
        for existing in [None, Some("something else")] {
            let env = Env::new("group-listed-shared");
            capture(&env);
            env.add("IMG_1.pef", "a raw the app cannot open");
            if let Some(content) = existing {
                env.add(r"Sorted\IMG_1.xmp", content);
            }

            let result = env
                .service()
                .execute_group(&group_of(&env, operation), &CancelToken::none());

            assert!(result.succeeded, "{operation:?}: {:?}", result.error);
            assert_eq!(env.read("IMG_1.xmp").as_deref(), Some("rating 1"));
            assert_eq!(env.read(r"Sorted\IMG_1.xmp").as_deref(), existing);
            assert!(
                result.members.iter().all(|m| !m.member.source.ends_with("IMG_1.xmp")),
                "{operation:?}"
            );
            for entry in env.entries() {
                assert!(!Env::manifest(&entry).iter().any(|name| name == "IMG_1.xmp"));
            }
            let report = result.companions.expect("report");
            assert_eq!(note_names(&report.left_behind), ["IMG_1.xmp", "IMG_1.acr"]);
        }
    }
}

#[test]
fn execute_group_with_carrying_off_takes_the_listed_sidecar_beside_another_raw() {
    let env = Env::new("group-listed-off");
    capture(&env);
    env.add("IMG_1.pef", "raw 2");

    let result = env
        .plain_service()
        .execute_group(&group_of(&env, FileOperationType::Move), &CancelToken::none());

    assert!(result.succeeded, "{:?}", result.error);
    assert!(result.companions.is_none());
    assert_eq!(env.files("Sorted"), ["IMG_1.cr2", "IMG_1.jpg", "IMG_1.xmp"]);
}

// What a Move or Copy meets at the destination

#[test]
fn a_raw_arriving_at_a_sidecar_there_takes_it_over_and_says_so() {
    for operation in [FileOperationType::Move, FileOperationType::Copy] {
        for neighbour in ["IMG_1.jpg", "IMG_1.nef"] {
            let env = Env::new("arrive-adopt");
            env.add("IMG_1.cr2", "raw");
            env.add(&format!(r"Sorted\{neighbour}"), "neighbour");
            env.add(r"Sorted\IMG_1.xmp", "rating of the neighbour");

            let result = env.run(&env.service(), "IMG_1.cr2", operation);

            assert!(result.succeeded, "{:?}", result.error);
            assert_eq!(env.read(r"Sorted\IMG_1.cr2").as_deref(), Some("raw"));
            let report = result.companions.expect("report");
            assert!(report.members.is_empty());
            assert_eq!(note_names(&report.adopted), ["IMG_1.xmp"], "{neighbour}");
            assert!(report.shared_there.is_empty());
            for code in ["en", "vi"] {
                let notice = report_notice(code, &report).expect("notice");
                assert!(notice.contains("IMG_1.xmp"), "{notice}");
            }
        }
    }
}

#[test]
fn a_sidecar_arriving_beside_another_raw_is_said_to_be_shared() {
    for operation in [FileOperationType::Move, FileOperationType::Copy] {
        let env = Env::new("arrive-shared");
        env.add("IMG_1.cr2", "raw");
        env.add("IMG_1.xmp", "rating 1");
        env.add(r"Sorted\IMG_1.nef", "other raw");

        let result = env.run(&env.service(), "IMG_1.cr2", operation);

        assert!(result.succeeded, "{:?}", result.error);
        assert_eq!(env.read(r"Sorted\IMG_1.xmp").as_deref(), Some("rating 1"));
        let report = result.companions.expect("report");
        assert_eq!(note_names(&report.shared_there), ["IMG_1.xmp"]);
        assert!(report.adopted.is_empty());
    }
}

#[test]
fn an_identical_sidecar_beside_another_raw_is_not_called_taken_over() {
    let env = Env::new("arrive-identical");
    env.add("IMG_1.cr2", "raw");
    env.add("IMG_1.xmp", "rating 1");
    env.add(r"Sorted\IMG_1.nef", "other raw");
    env.add(r"Sorted\IMG_1.xmp", "rating 1");

    let result = env.run(&env.service(), "IMG_1.cr2", FileOperationType::Move);

    assert!(result.succeeded, "{:?}", result.error);
    let report = result.companions.expect("report");
    assert_eq!(note_names(&report.already_there), ["IMG_1.xmp"]);
    assert_eq!(note_names(&report.shared_there), ["IMG_1.xmp"]);
    assert!(report.adopted.is_empty());
}

#[test]
fn an_arrival_that_changes_no_ownership_says_nothing() {
    // A RAW next to its JPEG only; a JPEG next to a RAW and that RAW's sidecar.
    for (photo, there) in [
        ("IMG_1.cr2", &["IMG_1.jpg"][..]),
        ("IMG_1.jpg", &["IMG_1.nef", "IMG_1.xmp"][..]),
    ] {
        let env = Env::new("arrive-quiet");
        env.add(photo, "photo");
        for name in there {
            env.add(&format!(r"Sorted\{name}"), "there");
        }

        let result = env.run(&env.service(), photo, FileOperationType::Move);

        assert!(result.succeeded, "{:?}", result.error);
        assert!(result.companions.is_none(), "{photo}: {:?}", result.companions);
    }
}

#[test]
fn an_arrival_with_carrying_off_says_nothing() {
    let env = Env::new("arrive-off");
    env.add("IMG_1.cr2", "raw");
    env.add(r"Sorted\IMG_1.xmp", "there");

    let result = env.run(&env.plain_service(), "IMG_1.cr2", FileOperationType::Move);

    assert!(result.succeeded, "{:?}", result.error);
    assert!(result.companions.is_none());
}

#[test]
fn a_group_arriving_beside_another_raw_names_each_base_sidecar_once() {
    let env = Env::new("arrive-group");
    capture(&env);
    env.add(r"Sorted\IMG_1.nef", "other raw");

    let result = env
        .service()
        .execute_group(&group_of(&env, FileOperationType::Move), &CancelToken::none());

    assert!(result.succeeded, "{:?}", result.error);
    let report = result.companions.expect("report");
    let mut shared = note_names(&report.shared_there);
    shared.sort_unstable();
    assert_eq!(shared, ["IMG_1.acr", "IMG_1.xmp"]);
    assert!(report.adopted.is_empty());
}

#[test]
fn a_group_arriving_at_an_orphan_sidecar_names_it_once() {
    let env = Env::new("arrive-group-orphan");
    capture(&env);
    std::fs::remove_file(env.root.join("IMG_1.acr")).expect("no .acr in the source");
    env.add(r"Sorted\IMG_1.acr", "orphan");

    let result = env
        .service()
        .execute_group(&group_of(&env, FileOperationType::Move), &CancelToken::none());

    assert!(result.succeeded, "{:?}", result.error);
    let report = result.companions.expect("report");
    assert_eq!(note_names(&report.adopted), ["IMG_1.acr"]);
    assert!(report.shared_there.is_empty());
}

#[test]
fn undo_group_move_is_lenient_about_sidecars_only_with_carrying_on() {
    for carrying in [true, false] {
        let env = Env::new("group-undo");
        capture(&env);
        let service = if carrying { env.service() } else { env.plain_service() };
        let mut undo = env.undo();
        let result = service.execute_group(&group_of(&env, FileOperationType::Move), &CancelToken::none());
        undo.register_group(&result);
        env.add(r"Sorted\IMG_1.xmp", "edited after the move");

        let undone = undo.undo_last();

        assert_eq!(undone.succeeded, carrying, "{:?}", undone.error_message);
        if carrying {
            assert_eq!(env.files(""), CAPTURE);
            assert_eq!(env.read("IMG_1.xmp").as_deref(), Some("edited after the move"));
        } else {
            assert_eq!(env.files("Sorted"), ["IMG_1.cr2", "IMG_1.jpg", "IMG_1.xmp"]);
        }
    }
}

// A failed action that leaves files out of place says so and names them

#[test]
fn execute_move_whose_moved_sidecar_cannot_come_back_names_it_and_reports_an_incomplete_rollback() {
    let env = Env::new("carry-stuck-sidecar");
    env.add("IMG_1.cr2", "raw");
    env.add("IMG_1.xmp", "x");
    let mover: MoveOverride = Arc::new(move |from: &Path, to: &Path| {
        std::fs::rename(from, to)?;
        if from.extension().is_some_and(|e| e == "xmp") {
            // Another program rewrites the sidecar right after it arrived.
            std::fs::write(to, "rewritten at the destination")?;
        }
        Ok(())
    });

    let result = env.run(
        &env.service().with_move_override(mover),
        "IMG_1.cr2",
        FileOperationType::Move,
    );

    assert!(!result.succeeded);
    assert!(!result.source_removed, "the photo is back");
    assert!(result.rollback_incomplete);
    assert_eq!(env.files("Sorted"), ["IMG_1.xmp"]);
    let error = result.error.expect("message");
    assert!(error.contains("Now in the destination folder: IMG_1.xmp."), "{error}");
    assert!(!error.contains("Still in the source folder"), "{error}");
}

#[test]
fn execute_copy_that_cannot_remove_its_copy_names_it_and_reports_an_incomplete_rollback() {
    let env = Env::new("carry-stuck-copy");
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(env.path("IMG_1.cr2"), b"raw");
    disk.add_file(env.path("IMG_1.xmp"), b"x");
    let hooks = Arc::new(HookFileSystem::new(disk.clone()));
    hooks.set_copy_hook(Some(Arc::new(|from: &Path, _: &Path| {
        from.extension()
            .is_some_and(|e| e == "xmp")
            .then(|| io::Error::other("sidecar refused"))
    })));
    let copied: PathBuf = env.root.join(r"Sorted\IMG_1.cr2");
    hooks.set_delete_hook(Some(Arc::new(move |path: &Path| {
        (path == copied).then(|| io::Error::other("locked"))
    })));
    let service = FileActionService::new(env.journal.clone(), hooks, Arc::new(FakeClock::new()), env.bin.clone())
        .with_carry_sidecars(Arc::new(|| true));

    let result = service.execute(&env.request("IMG_1.cr2", FileOperationType::Copy), &CancelToken::none());

    assert!(!result.succeeded);
    assert!(result.rollback_incomplete);
    let error = result.error.expect("message");
    assert!(error.contains("Now in the destination folder: IMG_1.cr2."), "{error}");
    assert!(!error.contains("Still in the source folder"), "{error}");
}

// Undo: the journal never claims a sidecar that stayed, and a dead one-photo entry is dropped

#[test]
fn undo_last_retry_with_the_sidecars_place_taken_does_not_journal_it_as_returned() {
    for failing in ["xmp", "acr"] {
        let env = Env::new("undo-retry-taken");
        env.raw_with_sidecars();
        let fail = Arc::new(AtomicBool::new(true));
        let armed = Arc::clone(&fail);
        let mover: MoveOverride = Arc::new(move |from: &Path, to: &Path| {
            if from.file_name().is_some_and(|n| n == "IMG_1.xmp") && armed.swap(false, Ordering::SeqCst) {
                return Err(io::Error::other("sharing violation"));
            }
            std::fs::rename(from, to)
        });
        let mut undo = env.undo().with_move_override(mover);
        let result = env.run(&env.service(), "IMG_1.cr2", FileOperationType::Move);
        undo.register(&result);
        assert!(!undo.undo_last().succeeded);
        env.add("IMG_1.xmp", "a newer one");
        if failing == "acr" {
            // Nothing is left to move: the retry resolves without a journal line of its own.
            std::fs::rename(env.root.join(r"Sorted\IMG_1.acr"), env.root.join("IMG_1.acr")).expect("by hand");
            std::fs::rename(env.root.join(r"Sorted\IMG_1.cr2.xmp"), env.root.join("IMG_1.cr2.xmp")).expect("by hand");
        }

        let second = undo.undo_last();

        assert!(second.succeeded, "{failing}: {:?}", second.error_message);
        assert!(second.error_message.expect("note").contains("IMG_1.xmp"), "{failing}");
        let undo_lines: Vec<JournalEntry> = env.entries().into_iter().filter(|e| e.undo == Some(true)).collect();
        let committed: Vec<&JournalEntry> = undo_lines
            .iter()
            .filter(|e| e.state == JournalState::Committed)
            .collect();
        assert!(!committed.is_empty(), "{failing}");
        for line in committed {
            assert!(
                !Env::manifest(line).iter().any(|name| name == "IMG_1.xmp"),
                "{failing}: {:?}",
                Env::manifest(line)
            );
        }
    }
}

#[test]
fn undo_last_drops_a_one_photo_move_whose_photo_is_gone() {
    let env = Env::new("undo-dead");
    let mut undo = moved(&env);
    std::fs::remove_file(env.root.join(r"Sorted\IMG_1.cr2")).expect("delete");

    let first = undo.undo_last();

    assert!(!first.succeeded);
    assert!(!undo.has_last_undo_action(), "it can never be undone");
    let second = undo.undo_last();
    assert_eq!(
        second.error_message.as_deref(),
        Some("There is no recent Move/Delete to undo.")
    );
    assert_eq!(env.files("Sorted"), ["IMG_1.acr", "IMG_1.cr2.xmp", "IMG_1.xmp"]);
}

// A cross-volume Move whose source is held open leaves a second copy: it is named

/// What a cross-volume `MoveFileExW` does with a source another program holds open: the copy arrives, the source stays.
fn copy_but_keep_source(extension: &'static str, report_error: bool) -> MoveOverride {
    Arc::new(move |from: &Path, to: &Path| {
        if from.extension().is_some_and(|e| e == extension) && !from.to_string_lossy().contains("Sorted") {
            std::fs::copy(from, to)?;
            return if report_error {
                Err(io::Error::other("the source is in use"))
            } else {
                Ok(())
            };
        }
        std::fs::rename(from, to)
    })
}

#[test]
fn execute_move_that_leaves_a_second_copy_of_a_held_sidecar_names_it() {
    for report_error in [false, true] {
        let env = Env::new("carry-held-sidecar");
        env.add("IMG_1.cr2", "raw");
        env.add("IMG_1.xmp", "x");

        let result = env.run(
            &env.service()
                .with_move_override(copy_but_keep_source("xmp", report_error)),
            "IMG_1.cr2",
            FileOperationType::Move,
        );

        assert!(!result.succeeded, "{report_error}");
        assert!(!result.source_removed, "the photo is back");
        assert_eq!(env.files(""), ["IMG_1.cr2", "IMG_1.xmp"]);
        assert_eq!(env.files("Sorted"), ["IMG_1.xmp"]);
        assert!(result.rollback_incomplete, "{report_error}");
        let error = result.error.expect("message");
        assert!(error.contains("Now in the destination folder: IMG_1.xmp."), "{error}");
        assert!(!error.contains("Still in the source folder"), "{error}");
        assert_eq!(env.entries().last().map(|e| e.state), Some(JournalState::Failed));
    }
}

#[test]
fn execute_move_does_not_name_a_foreign_file_that_blocked_a_sidecar() {
    let env = Env::new("carry-foreign-blocker");
    env.add("IMG_1.cr2", "raw");
    env.add("IMG_1.xmp", "x");
    let mover: MoveOverride = Arc::new(move |from: &Path, to: &Path| {
        if from.extension().is_some_and(|e| e == "xmp") {
            std::fs::write(to, "another program's file")?;
            return Err(io::Error::other("exists"));
        }
        std::fs::rename(from, to)
    });

    let result = env.run(
        &env.service().with_move_override(mover),
        "IMG_1.cr2",
        FileOperationType::Move,
    );

    assert!(!result.succeeded);
    assert!(!result.rollback_incomplete);
    let error = result.error.expect("message");
    assert!(!error.contains("Now in the destination folder"), "{error}");
}

#[test]
fn execute_group_move_with_carrying_that_leaves_files_out_of_place_flags_and_names_them() {
    let env = Env::new("group-held-sidecar");
    capture(&env);

    let result = env
        .service()
        .with_move_override(copy_but_keep_source("acr", false))
        .execute_group(&group_of(&env, FileOperationType::Move), &CancelToken::none());

    assert!(!result.succeeded);
    assert!(result.rollback_incomplete);
    assert_eq!(env.files("Sorted"), ["IMG_1.acr"]);
    assert_eq!(env.files(""), CAPTURE);
    let error = result.error.expect("message");
    assert!(error.contains("Now in the destination folder: IMG_1.acr."), "{error}");
}

#[test]
fn execute_group_move_without_carried_sidecars_or_rolled_back_is_not_flagged() {
    // Carrying off: the result is as before, whatever is left.
    let env = Env::new("group-held-off");
    capture(&env);
    let off = env
        .plain_service()
        .with_move_override(copy_but_keep_source("cr2", false))
        .execute_group(&group_of(&env, FileOperationType::Move), &CancelToken::none());
    assert!(!off.succeeded);
    assert!(!off.rollback_incomplete);
    assert!(!off.error.expect("message").contains("Now in the destination folder"));

    // Carrying on and fully rolled back.
    let env = Env::new("group-rolled-back");
    capture(&env);
    std::fs::create_dir_all(env.root.join(r"Sorted\IMG_1.acr")).expect("blocker");
    let rolled_back = env
        .service()
        .execute_group(&group_of(&env, FileOperationType::Move), &CancelToken::none());
    assert!(!rolled_back.succeeded);
    assert!(!rolled_back.rollback_incomplete);
    assert_eq!(env.files(""), CAPTURE);
}

#[test]
fn execute_move_and_copy_of_a_jpeg_beside_an_unopenable_raw_leave_its_sidecar_and_say_so() {
    for operation in [FileOperationType::Move, FileOperationType::Copy] {
        let env = Env::new("carry-foreign-raw");
        env.add("IMGP1.PEF", "raw");
        env.add("IMGP1.JPG", "jpg");
        env.add("IMGP1.xmp", "rating of the PEF");

        let result = env.run(&env.service(), "IMGP1.JPG", operation);

        assert!(result.succeeded, "{:?}", result.error);
        assert_eq!(env.files("Sorted"), ["IMGP1.JPG"], "{operation:?}");
        assert_eq!(env.read("IMGP1.xmp").as_deref(), Some("rating of the PEF"));
        let report = result.companions.expect("report");
        assert_eq!(note_names(&report.left_behind), ["IMGP1.xmp"], "{operation:?}");
    }
}
