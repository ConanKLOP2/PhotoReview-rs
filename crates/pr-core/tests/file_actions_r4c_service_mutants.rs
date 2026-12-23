//! Mutation killers for the rename sidecar carrying of `docs/LIGHTROOM-PLAN.md` R4c (`would_own_base`, the new-name checks of
//! `plan_renamed_sidecars`, the wording of the leftovers of a failed single action). Everything runs on a
//! [`FakeFileSystem`] / [`TempRoot`] and a [`FakeRecycleBin`]: no real Recycle Bin is ever touched (AGENTS.md).

use std::io;
use std::path::Path;
use std::sync::Arc;

use pr_core::abstractions::{Clock, FileSystem, RecycleBin};
use pr_core::app_paths::AppPaths;
use pr_core::file_actions::journal::OperationJournal;
use pr_core::file_actions::rename::RenameRequest;
use pr_core::file_actions::service::FileActionService;
use pr_core::file_actions::types::{FileActionRequest, FileActionResult};
use pr_core::file_actions::undo::MoveOverride;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::model::FileOperationType;
use pr_core::sync::CancelToken;
use pr_test_support::{FakeClock, FakeFileSystem, FakeRecycleBin, TempRoot};

/// Files on a fake disk, a journal on it, a fake Recycle Bin over it.
struct FakeEnv {
    disk: Arc<FakeFileSystem>,
    bin: Arc<FakeRecycleBin>,
    journal: Arc<OperationJournal>,
}

impl FakeEnv {
    fn new(folder: &str, files: &[&str]) -> Self {
        let disk = Arc::new(FakeFileSystem::new());
        disk.add_dir(folder);
        for file in files {
            disk.add_file(*file, b"content");
        }
        let bin = Arc::new(FakeRecycleBin::new(disk.clone()));
        let paths = AppPaths::new(Path::new(r"C:\data"), None, false);
        let fs: Arc<dyn FileSystem> = disk.clone();
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
        let journal = Arc::new(OperationJournal::new(&paths, fs, clock));
        Self { disk, bin, journal }
    }

    fn service(&self) -> FileActionService {
        let bin: Arc<dyn RecycleBin> = self.bin.clone();
        FileActionService::new(self.journal.clone(), self.disk.clone(), Arc::new(FakeClock::new()), bin)
            .with_carry_sidecars(Arc::new(|| true))
    }

    fn rename(&self, from: &str, to: &str) -> FileActionResult {
        self.service().rename(
            &RenameRequest {
                source: from.to_owned(),
                new_file_name: to.to_owned(),
            },
            &CancelToken::none(),
        )
    }

    fn exists(&self, path: &str) -> bool {
        self.disk.file_exists(Path::new(path))
    }
}

// would_own_base: the "<base> is itself an image" guard needs both halves

#[test]
fn rename_to_a_name_whose_base_looks_like_a_raw_that_is_not_there_takes_the_sidecar() {
    // `Sea.cr2.jpg` has the base `Sea.cr2`, which has an image extension but no such file: the sidecar is the JPEG's.
    let env = FakeEnv::new(r"C:\shots", &[r"C:\shots\IMG_1.jpg", r"C:\shots\IMG_1.xmp"]);

    let result = env.rename(r"C:\shots\IMG_1.jpg", "Sea.cr2.jpg");

    assert!(result.succeeded, "{:?}", result.error);
    assert!(env.exists(r"C:\shots\Sea.cr2.jpg"));
    assert!(env.exists(r"C:\shots\Sea.cr2.xmp"), "the sidecar went with the photo");
    assert!(!env.exists(r"C:\shots\IMG_1.xmp"));
    assert!(
        result
            .companions
            .as_ref()
            .is_none_or(|report| report.name_taken.is_empty())
    );
}

#[test]
fn rename_to_a_name_whose_base_is_an_extensionless_file_takes_the_sidecar() {
    // A file called `Sea` is no image: it does not own `Sea.xmp`.
    let env = FakeEnv::new(
        r"C:\shots",
        &[r"C:\shots\IMG_1.jpg", r"C:\shots\IMG_1.xmp", r"C:\shots\Sea"],
    );

    let result = env.rename(r"C:\shots\IMG_1.jpg", "Sea.jpg");

    assert!(result.succeeded, "{:?}", result.error);
    assert!(env.exists(r"C:\shots\Sea.jpg"));
    assert!(env.exists(r"C:\shots\Sea.xmp"));
    assert!(!env.exists(r"C:\shots\IMG_1.xmp"));
    assert!(
        result
            .companions
            .as_ref()
            .is_none_or(|report| report.name_taken.is_empty())
    );
}

#[test]
fn rename_to_a_name_whose_base_is_an_existing_image_leaves_the_sidecar() {
    // The same guard, the other way: `Sea.cr2` is there, so `Sea.cr2.xmp` is its sidecar and the JPEG's stays.
    let env = FakeEnv::new(
        r"C:\shots",
        &[r"C:\shots\IMG_1.jpg", r"C:\shots\IMG_1.xmp", r"C:\shots\Sea.cr2"],
    );

    let result = env.rename(r"C:\shots\IMG_1.jpg", "Sea.cr2.jpg");

    assert!(result.succeeded, "{:?}", result.error);
    assert!(env.exists(r"C:\shots\IMG_1.xmp"), "kept under the old name");
    assert!(!env.exists(r"C:\shots\Sea.cr2.xmp"));
    assert_eq!(result.companions.expect("report").name_taken, [r"C:\shots\IMG_1.xmp"]);
}

// plan_renamed_sidecars: a new sidecar name is refused when it is too long OR its path is

#[test]
fn rename_is_refused_when_only_the_sidecar_name_is_longer_than_a_file_name_may_be() {
    // In a drive root the whole path stays under the limit, while `<name>.cr2.xmp` has 256 characters.
    let photo = format!("{}.cr2", "a".repeat(248));
    assert_eq!(photo.len(), 252);
    let env = FakeEnv::new(r"C:\", &[r"C:\IMG_1.cr2", r"C:\IMG_1.cr2.xmp"]);

    let result = env.rename(r"C:\IMG_1.cr2", &photo);

    assert!(!result.succeeded);
    let error = result.error.expect("message");
    assert!(
        error.contains("not valid") && error.contains(&format!("{photo}.xmp")),
        "{error}"
    );
    assert!(env.exists(r"C:\IMG_1.cr2") && env.exists(r"C:\IMG_1.cr2.xmp"));
    assert!(!env.exists(&format!(r"C:\{photo}")));
}

#[test]
fn rename_is_refused_when_only_the_sidecar_path_is_longer_than_the_path_limit() {
    // The photo's new path has 259 characters, the `.cr2.xmp` one 263; every name is a valid file name.
    let folder = format!(r"C:\{}", "d".repeat(97));
    assert_eq!(folder.len(), 100);
    let photo = format!("{}.cr2", "b".repeat(154));
    assert_eq!(folder.len() + 1 + photo.len(), 259);
    let source = format!(r"{folder}\IMG_1.cr2");
    let sidecar = format!(r"{folder}\IMG_1.cr2.xmp");
    let env = FakeEnv::new(&folder, &[&source, &sidecar]);

    let result = env.rename(&source, &photo);

    assert!(!result.succeeded);
    let error = result.error.expect("message");
    assert!(
        error.contains("not valid") && error.contains(&format!("{photo}.xmp")),
        "{error}"
    );
    assert!(env.exists(&source) && env.exists(&sidecar));
}

// Leftovers of a failed single action are worded by what the action is

/// A photo in `Sorted` that another program rewrites while its sidecar is refused.
#[test]
fn move_into_a_folder_that_cannot_be_rolled_back_words_the_leftovers_by_folder() {
    let root = TempRoot::new("r4c-move-words");
    let fs: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let journal = Arc::new(OperationJournal::new(
        &AppPaths::new(&root.join("appdata"), None, false),
        fs.clone(),
        clock,
    ));
    let bin: Arc<dyn RecycleBin> = Arc::new(FakeRecycleBin::new(Arc::new(FakeFileSystem::new())));
    std::fs::create_dir_all(root.join("shots")).expect("create folder");
    std::fs::write(root.join("shots").join("IMG_1.cr2"), "raw").expect("write");
    std::fs::write(root.join("shots").join("IMG_1.xmp"), "x").expect("write");
    let moved_photo = root.join("shots").join("Sorted").join("IMG_1.cr2");
    let mover: MoveOverride = Arc::new(move |from: &Path, to: &Path| {
        if from.extension().is_some_and(|e| e == "xmp") {
            std::fs::write(&moved_photo, "someone else's bytes")?;
            return Err(io::Error::other("sidecar refused"));
        }
        std::fs::rename(from, to)
    });
    let service = FileActionService::new(journal, fs, Arc::new(FakeClock::new()), bin)
        .with_carry_sidecars(Arc::new(|| true))
        .with_move_override(mover);
    let mut request = FileActionRequest::new(
        root.join("shots").join("IMG_1.cr2").to_string_lossy().into_owned(),
        FileOperationType::Move,
    );
    request.destination = Some("Sorted".to_owned());

    let result = service.execute(&request, &CancelToken::none());

    assert!(!result.succeeded);
    assert!(result.rollback_incomplete && result.source_removed);
    let error = result.error.expect("message");
    assert!(error.contains("Now in the destination folder: IMG_1.cr2."), "{error}");
    assert!(error.contains("Still in the source folder: IMG_1.xmp."), "{error}");
    assert!(
        !error.contains("new name") && !error.contains("old name"),
        "a move is not worded as a rename: {error}"
    );
}

#[test]
fn delete_whose_photo_vanishes_words_the_leftovers_by_folder_not_as_a_rename() {
    let env = FakeEnv::new(r"C:\shots", &[r"C:\shots\IMG_1.cr2", r"C:\shots\IMG_1.xmp"]);
    let disk = env.disk.clone();
    env.bin.set_send_hook(Some(Arc::new(move |sent: &Path| {
        disk.delete(sent).expect("delete");
        Some(io::Error::other("deleted permanently"))
    })));

    let result = env.service().execute(
        &FileActionRequest::new(r"C:\shots\IMG_1.cr2", FileOperationType::Recycle),
        &CancelToken::none(),
    );

    assert!(!result.succeeded);
    assert!(result.source_removed && result.rollback_incomplete);
    let error = result.error.expect("message");
    assert!(error.contains("Still in the source folder: IMG_1.xmp."), "{error}");
    assert!(
        !error.contains("new name") && !error.contains("old name"),
        "a delete is not worded as a rename: {error}"
    );
}
