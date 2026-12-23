//! Rename carries the `.xmp`/`.acr` sidecars, with Undo and Recovery (`docs/LIGHTROOM-PLAN.md` R4c, Rust-only: no C#
//! test to port). Real files under a [`TempRoot`] (case-only renames need NTFS); the Recycle Bin is a fake that is never
//! asked (AGENTS.md).

use std::io;
use std::path::Path;
use std::sync::Arc;

use pr_core::abstractions::{Clock, FileSystem, RecycleBin};
use pr_core::app_paths::AppPaths;
use pr_core::catalog::types::CaptureGroup;
use pr_core::file_actions::companion_texts::report_notice;
use pr_core::file_actions::journal::OperationJournal;
use pr_core::file_actions::journal_line::JournalEntry;
use pr_core::file_actions::recovery_check::{RecoveryFileCheck, RecoveryVerdict};
use pr_core::file_actions::recovery_retry::{EnglishRecoveryRetryTexts, RecoveryRetryService};
use pr_core::file_actions::rename::RenameRequest;
use pr_core::file_actions::service::FileActionService;
use pr_core::file_actions::types::{CaptureGroupActionResult, FileActionResult};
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
    fn new(label: &str, files: &[(&str, &str)]) -> Self {
        let root = TempRoot::new(label);
        let fs: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
        let paths = AppPaths::new(&root.join("appdata"), None, false);
        let journal = Arc::new(OperationJournal::new(&paths, fs.clone(), clock));
        let bin: Arc<dyn RecycleBin> = Arc::new(FakeRecycleBin::new(Arc::new(FakeFileSystem::new())));
        let env = Self { root, fs, journal, bin };
        std::fs::create_dir_all(env.root.join("shots")).expect("create folder");
        for (name, content) in files {
            env.add(name, content);
        }
        env
    }

    fn path(&self, name: &str) -> String {
        self.root.join("shots").join(name).to_string_lossy().into_owned()
    }

    fn add(&self, name: &str, content: &str) {
        std::fs::write(self.path(name), content).expect("write file");
    }

    fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.path(name)).ok()
    }

    /// The names as the folder stores them, sorted.
    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.root.join("shots"))
            .expect("list")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort_unstable();
        names
    }

    fn plain_service(&self) -> FileActionService {
        self.service_on(self.fs.clone())
    }

    fn service_on(&self, fs: Arc<dyn FileSystem>) -> FileActionService {
        FileActionService::new(self.journal.clone(), fs, Arc::new(FakeClock::new()), self.bin.clone())
    }

    fn service(&self) -> FileActionService {
        self.plain_service().with_carry_sidecars(Arc::new(|| true))
    }

    fn rename(&self, service: &FileActionService, from: &str, to: &str) -> FileActionResult {
        service.rename(
            &RenameRequest {
                source: self.path(from),
                new_file_name: to.to_owned(),
            },
            &CancelToken::none(),
        )
    }

    fn rename_capture(&self, service: &FileActionService, stem: &str) -> CaptureGroupActionResult {
        let group = CaptureGroup::new(
            self.path("IMG_1.jpg"),
            self.path("IMG_1.cr2"),
            Some(self.path("IMG_1.xmp")),
        )
        .expect("group");
        service.rename_group(&group, stem, &CancelToken::none())
    }

    fn undo(&self) -> UndoService {
        UndoService::new(
            self.journal.clone(),
            self.fs.clone(),
            self.bin.clone(),
            Arc::new(EnglishUndoTexts),
        )
    }

    fn entries(&self) -> Vec<JournalEntry> {
        let mut entries = Vec::new();
        self.journal
            .read_entries(&mut |entry| entries.push(entry))
            .expect("read journal");
        entries
    }
}

/// The file names of a journal line's members: (sources, destinations).
fn manifest(entry: &JournalEntry) -> (Vec<String>, Vec<String>) {
    let name = |path: &str| {
        Path::new(path)
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned()
    };
    entry
        .group_members
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|member| {
            (
                name(&member.source),
                name(member.destination.as_deref().expect("destination")),
            )
        })
        .unzip()
}

fn names(paths: &[String]) -> Vec<&str> {
    paths
        .iter()
        .map(|path| Path::new(path).file_name().expect("name").to_str().expect("text"))
        .collect()
}

/// What the user reads about a sidecar that stays because another photo owns it too.
const SHARED: &str = "Sidecar left in place (shared with another photo or ambiguous): IMG_1.xmp.";
/// And about one that stays because of the chosen new name.
const NEW_NAME: &str = "Sidecar kept under the old name (under the new name it would belong to another photo or be \
                        shared with one): IMG_1.xmp.";

const RAW_FILES: [(&str, &str); 4] = [
    ("IMG_1.cr2", "raw"),
    ("IMG_1.xmp", "rating"),
    ("IMG_1.acr", "develop"),
    ("IMG_1.cr2.xmp", "qualified"),
];
const RENAMED_RAW: [&str; 4] = ["Sea.acr", "Sea.cr2", "Sea.cr2.xmp", "Sea.xmp"];

#[test]
fn rename_with_carrying_takes_every_sidecar_as_one_manifest_line_and_undo_returns_them() {
    let env = Env::new("rename-carry", &RAW_FILES);

    let result = env.rename(&env.service(), "IMG_1.cr2", "Sea.cr2");

    assert!(result.succeeded, "{:?}", result.error);
    assert_eq!(result.destination_path.as_deref(), Some(env.path("Sea.cr2").as_str()));
    assert_eq!(env.files(), RENAMED_RAW);
    assert_eq!(env.read("Sea.xmp").as_deref(), Some("rating"));
    assert_eq!(env.read("Sea.cr2.xmp").as_deref(), Some("qualified"));
    let entries = env.entries();
    assert_eq!(entries.len(), 2, "one Prepared and one Committed line");
    assert_eq!(entries[1].state, JournalState::Committed);
    assert_eq!(
        manifest(&entries[1]),
        (
            vec!["IMG_1.cr2", "IMG_1.xmp", "IMG_1.acr", "IMG_1.cr2.xmp"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            vec!["Sea.cr2", "Sea.xmp", "Sea.acr", "Sea.cr2.xmp"]
                .into_iter()
                .map(str::to_owned)
                .collect()
        )
    );

    env.add("Sea.xmp", "rated again since");
    let mut undo = env.undo();
    undo.register(&result);
    let undone = undo.undo_last();

    assert!(undone.succeeded, "{:?}", undone.error_message);
    assert_eq!(env.files(), ["IMG_1.acr", "IMG_1.cr2", "IMG_1.cr2.xmp", "IMG_1.xmp"]);
    assert_eq!(env.read("IMG_1.xmp").as_deref(), Some("rated again since"));
}

#[test]
fn rename_with_carrying_off_or_without_a_sidecar_writes_a_plain_line() {
    for (files, carrying) in [(&RAW_FILES[..], false), (&RAW_FILES[..1], true)] {
        let env = Env::new("rename-plain", files);
        let service = if carrying { env.service() } else { env.plain_service() };

        let result = env.rename(&service, "IMG_1.cr2", "Sea.cr2");

        assert!(result.succeeded, "{carrying}: {:?}", result.error);
        assert!(result.companions.is_none(), "{carrying}");
        assert!(env.entries().iter().all(|entry| entry.group_members.is_none()));
        assert_eq!(env.files().len(), files.len());
        assert!(env.read("IMG_1.xmp").is_some() == !carrying);
    }
}

#[test]
fn rename_onto_a_different_sidecar_is_refused_and_an_identical_one_is_skipped() {
    let env = Env::new("rename-collision", &RAW_FILES);
    env.add("Sea.acr", "someone else's");

    let refused = env.rename(&env.service(), "IMG_1.cr2", "Sea.cr2");

    assert!(!refused.succeeded);
    let error = refused.error.expect("message");
    assert!(
        error.contains("Sea.acr") && error.contains("Nothing was renamed"),
        "{error}"
    );
    assert!(env.entries().is_empty(), "nothing is journaled");
    assert_eq!(env.files().len(), 5);
    assert_eq!(env.read("Sea.acr").as_deref(), Some("someone else's"));

    env.add("Sea.acr", "develop");
    let skipped = env.rename(&env.service(), "IMG_1.cr2", "Sea.cr2");

    assert!(skipped.succeeded, "{:?}", skipped.error);
    let report = skipped.companions.expect("report");
    assert_eq!(names(&report.already_there), ["IMG_1.acr"]);
    assert_eq!(
        env.files(),
        ["IMG_1.acr", "Sea.acr", "Sea.cr2", "Sea.cr2.xmp", "Sea.xmp"]
    );
}

#[test]
fn rename_leaves_the_base_sidecar_that_the_old_or_new_name_shares() {
    // (the other file, renamed photo, new name, files afterwards, what the user is told)
    let cases: [(&str, &str, &str, [&str; 3], &str); 5] = [
        // Two RAWs own the sidecar together.
        (
            "IMG_1.nef",
            "IMG_1.cr2",
            "Sea.cr2",
            ["IMG_1.nef", "IMG_1.xmp", "Sea.cr2"],
            SHARED,
        ),
        // The RAW at the new name would share it.
        (
            "Sea.nef",
            "IMG_1.cr2",
            "Sea.cr2",
            ["IMG_1.xmp", "Sea.cr2", "Sea.nef"],
            NEW_NAME,
        ),
        // A JPEG renamed beside a RAW would hand its sidecar to the RAW.
        (
            "Sea.cr2",
            "IMG_1.jpg",
            "Sea.jpg",
            ["IMG_1.xmp", "Sea.cr2", "Sea.jpg"],
            NEW_NAME,
        ),
        // Or share it with another image.
        (
            "Sea.png",
            "IMG_1.jpg",
            "Sea.jpg",
            ["IMG_1.xmp", "Sea.jpg", "Sea.png"],
            NEW_NAME,
        ),
        // `Sea.cr2.xmp` is the sidecar of the image `Sea.cr2`.
        (
            "Sea.cr2",
            "IMG_1.jpg",
            "Sea.cr2.jpg",
            ["IMG_1.xmp", "Sea.cr2", "Sea.cr2.jpg"],
            NEW_NAME,
        ),
    ];
    for (other, from, to, after, told) in cases {
        let env = Env::new(
            "rename-shared",
            &[(from, "photo"), ("IMG_1.xmp", "x"), (other, "other")],
        );

        let result = env.rename(&env.service(), from, to);

        assert!(result.succeeded, "{other} {to}: {:?}", result.error);
        let report = result.companions.expect("report");
        assert_eq!(report_notice("en", &report).as_deref(), Some(told), "{other} {to}");
        assert_eq!(env.files(), after, "{other} {to}");
    }
}

#[test]
fn rename_of_a_raw_beside_its_jpeg_name_takes_the_sidecar() {
    // The RAW owns the base name, so a JPEG already there does not share it.
    let env = Env::new(
        "rename-raw-owns",
        &[("IMG_1.cr2", "raw"), ("IMG_1.xmp", "x"), ("Sea.jpg", "other")],
    );

    let result = env.rename(&env.service(), "IMG_1.cr2", "Sea.cr2");

    assert!(result.succeeded, "{:?}", result.error);
    assert_eq!(env.files(), ["Sea.cr2", "Sea.jpg", "Sea.xmp"]);
}

#[test]
fn rename_of_a_jpeg_beside_its_raw_leaves_the_raws_sidecar_and_takes_its_own() {
    let env = Env::new(
        "rename-jpeg",
        &[
            ("IMG_1.jpg", "jpg"),
            ("IMG_1.cr2", "raw"),
            ("IMG_1.xmp", "raw's"),
            ("IMG_1.jpg.xmp", "jpg's"),
        ],
    );

    let result = env.rename(&env.service(), "IMG_1.jpg", "Sea.jpg");

    assert!(result.succeeded, "{:?}", result.error);
    assert_eq!(env.files(), ["IMG_1.cr2", "IMG_1.xmp", "Sea.jpg", "Sea.jpg.xmp"]);
}

#[test]
fn rename_that_only_changes_case_respells_the_sidecars_and_undo_restores_the_spelling() {
    let env = Env::new(
        "rename-case",
        &[("img_1.cr2", "raw"), ("img_1.xmp", "x"), ("img_1.cr2.xmp", "q")],
    );

    let result = env.rename(&env.service(), "img_1.cr2", "IMG_1.cr2");

    assert!(result.succeeded, "{:?}", result.error);
    assert!(result.companions.as_ref().expect("report").already_there.is_empty());
    assert_eq!(env.files(), ["IMG_1.cr2", "IMG_1.cr2.xmp", "IMG_1.xmp"]);

    let mut undo = env.undo();
    undo.register(&result);
    let undone = undo.undo_last();

    assert!(undone.succeeded, "{:?}", undone.error_message);
    assert_eq!(env.files(), ["img_1.cr2", "img_1.cr2.xmp", "img_1.xmp"]);
}

#[test]
fn rename_stops_before_anything_when_a_sidecar_cannot_be_looked_up_read_or_named() {
    // The new sidecar name is longer than a file name may be, although the photo's own name is not.
    let env = Env::new("rename-long", &[("IMG_1.cr2", "raw"), ("IMG_1.cr2.xmp", "q")]);
    let long = format!("{}.cr2", "a".repeat(248));
    let result = env.rename(&env.service(), "IMG_1.cr2", &long);
    assert!(!result.succeeded);
    assert!(result.error.expect("message").contains("not valid"));
    assert_eq!(env.files(), ["IMG_1.cr2", "IMG_1.cr2.xmp"]);
    assert!(env.entries().is_empty());

    for (op, path, text) in [
        (FsOp::EnumerateFiles, "", "enumeratefiles fault"),
        (FsOp::Stat, "IMG_1.xmp", "stat fault"),
    ] {
        let disk = Arc::new(FakeFileSystem::new());
        let env = Env::new("rename-unreadable", &[]);
        for (name, content) in RAW_FILES {
            disk.add_file(env.path(name), content.as_bytes());
        }
        let folder = env.root.join("shots").to_string_lossy().into_owned();
        let failing = if path.is_empty() { folder } else { env.path(path) };
        disk.fail(op, &failing, io::ErrorKind::PermissionDenied);
        let service = env.service_on(disk.clone()).with_carry_sidecars(Arc::new(|| true));

        let result = env.rename(&service, "IMG_1.cr2", "Sea.cr2");

        assert!(!result.succeeded, "{op:?}");
        let error = result.error.expect("message").to_lowercase();
        assert!(error.contains(text), "{error}");
        disk.clear_faults();
        assert!(disk.file_exists(Path::new(&env.path("IMG_1.cr2"))), "{op:?}");
        assert!(env.entries().is_empty(), "{op:?}");
    }

    // The real disk answers "not there" for a file it cannot inspect: here the sidecar goes between listing and stat.
    let env = Env::new("rename-uninspectable", &[]);
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(env.path("IMG_1.cr2"), b"raw");
    disk.add_file(env.path("IMG_1.xmp"), b"x");
    let hooks = Arc::new(HookFileSystem::new(disk.clone()));
    let inner = disk.clone();
    let sidecar = env.path("IMG_1.xmp");
    hooks.set_stat_hook(Some(Arc::new(move |path: &Path| {
        (path == Path::new(&sidecar))
            .then(|| inner.delete(path).err())
            .flatten()
    })));
    let service = env.service_on(hooks).with_carry_sidecars(Arc::new(|| true));

    let result = env.rename(&service, "IMG_1.cr2", "Sea.cr2");

    let error = result.error.expect("message");
    assert!(
        error.contains("cannot be read") && error.contains("Nothing was renamed"),
        "{error}"
    );
    assert!(disk.file_exists(Path::new(&env.path("IMG_1.cr2"))));
}

/// Moves like the disk, except that a `refused` file cannot be moved.
fn refusing(refused: &'static [&'static str]) -> MoveOverride {
    Arc::new(move |from: &Path, to: &Path| {
        if refused.iter().any(|name| from.ends_with(name)) {
            return Err(io::Error::other("held open"));
        }
        std::fs::rename(from, to)
    })
}

#[test]
fn rename_that_fails_on_a_sidecar_is_rolled_back() {
    let env = Env::new("rename-rollback", &RAW_FILES);
    let service = env.service().with_move_override(refusing(&["IMG_1.acr"]));

    let result = env.rename(&service, "IMG_1.cr2", "Sea.cr2");

    assert!(!result.succeeded);
    assert!(!result.rollback_incomplete && !result.source_removed, "{result:?}");
    assert_eq!(env.files(), ["IMG_1.acr", "IMG_1.cr2", "IMG_1.cr2.xmp", "IMG_1.xmp"]);
    assert_eq!(env.entries().last().expect("line").state, JournalState::Dismissed);
}

/// The photo is renamed, then changes under its new name while the `.acr` refuses: it cannot be taken back.
fn half_renamed(env: &Env) -> FileActionResult {
    let renamed = env.path("Sea.cr2");
    let stuck: MoveOverride = Arc::new(move |from: &Path, to: &Path| {
        if from.ends_with("IMG_1.acr") {
            std::fs::write(&renamed, "edited by another program")?;
            return Err(io::Error::other("held open"));
        }
        std::fs::rename(from, to)
    });
    let service = env.service().with_move_override(stuck);
    env.rename(&service, "IMG_1.cr2", "Sea.cr2")
}

#[test]
fn rename_that_cannot_be_rolled_back_names_the_files_under_their_new_and_old_names() {
    let env = Env::new("rename-stuck", &RAW_FILES);

    let result = half_renamed(&env);

    assert!(!result.succeeded);
    assert!(result.rollback_incomplete && result.source_removed, "{result:?}");
    let error = result.error.expect("message");
    assert!(error.contains("Already under the new name: Sea.cr2."), "{error}");
    assert!(
        error.contains("Still under the old name: IMG_1.xmp, IMG_1.acr, IMG_1.cr2.xmp."),
        "{error}"
    );
}

#[test]
fn recovery_retry_finishes_a_half_done_rename_with_its_sidecars() {
    let env = Env::new("rename-retry", &RAW_FILES);
    let written = std::fs::metadata(env.path("IMG_1.cr2"))
        .and_then(|meta| meta.modified())
        .expect("stamp");
    assert!(!half_renamed(&env).succeeded);
    // The user puts the photo back as it was journaled: same content and write time.
    std::fs::remove_file(env.path("Sea.cr2")).expect("remove");
    env.add("IMG_1.cr2", "raw");
    std::fs::File::options()
        .write(true)
        .open(env.path("IMG_1.cr2"))
        .and_then(|file| file.set_modified(written))
        .expect("restore the write time");
    let failed = env.entries().pop().expect("line");
    assert_eq!(failed.state, JournalState::Failed);
    assert_eq!(failed.op_type, FileOperationType::Move);

    let checked = RecoveryFileCheck::new(env.fs.clone()).check(&failed);
    let result = RecoveryRetryService::new(
        env.journal.clone(),
        env.fs.clone(),
        Arc::new(FakeClock::new()),
        Arc::new(EnglishRecoveryRetryTexts),
    )
    .retry_move_or_copy(&failed, false, &CancelToken::none())
    .expect("not cancelled");

    assert_eq!(checked.verdict, RecoveryVerdict::CanRetry);
    assert!(result.succeeded, "{}", result.message);
    assert_eq!(env.files(), RENAMED_RAW);
}

// Capture groups (RAW + JPEG)

const CAPTURE_FILES: [(&str, &str); 6] = [
    ("IMG_1.jpg", "jpg"),
    ("IMG_1.cr2", "raw"),
    ("IMG_1.xmp", "rating"),
    ("IMG_1.acr", "develop"),
    ("IMG_1.jpg.xmp", "jpg's"),
    ("IMG_1.cr2.xmp", "raw's"),
];
const CAPTURE_BEFORE: [&str; 6] = [
    "IMG_1.acr",
    "IMG_1.cr2",
    "IMG_1.cr2.xmp",
    "IMG_1.jpg",
    "IMG_1.jpg.xmp",
    "IMG_1.xmp",
];
const CAPTURE_AFTER: [&str; 6] = ["Sea.acr", "Sea.cr2", "Sea.cr2.xmp", "Sea.jpg", "Sea.jpg.xmp", "Sea.xmp"];

#[test]
fn rename_group_with_carrying_takes_the_sidecars_the_group_does_not_list() {
    let env = Env::new("rename-group", &CAPTURE_FILES);

    let result = env.rename_capture(&env.service(), "Sea");

    assert!(result.succeeded, "{:?}", result.error);
    assert_eq!(env.files(), CAPTURE_AFTER);
    assert_eq!(result.members.len(), 6);
    assert!(result.companions.as_ref().expect("report").left_behind.is_empty());

    let mut undo = env.undo();
    undo.register_group(&result);
    let undone = undo.undo_last();

    assert!(undone.succeeded, "{:?}", undone.error_message);
    assert_eq!(env.files(), CAPTURE_BEFORE);
}

#[test]
fn rename_group_with_carrying_off_renames_only_the_listed_files() {
    let env = Env::new("rename-group-off", &CAPTURE_FILES);

    let result = env.rename_capture(&env.plain_service(), "Sea");

    assert!(result.succeeded, "{:?}", result.error);
    assert!(result.companions.is_none());
    assert_eq!(
        env.files(),
        [
            "IMG_1.acr",
            "IMG_1.cr2.xmp",
            "IMG_1.jpg.xmp",
            "Sea.cr2",
            "Sea.jpg",
            "Sea.xmp"
        ]
    );
}

#[test]
fn rename_group_is_refused_before_anything_when_an_unlisted_sidecar_collides() {
    let env = Env::new("rename-group-collision", &CAPTURE_FILES);
    env.add("Sea.jpg.xmp", "someone else's");

    let result = env.rename_capture(&env.service(), "Sea");

    assert!(!result.succeeded);
    assert!(result.error.expect("message").contains("Sea.jpg.xmp"));
    assert_eq!(env.files().len(), 7);
    assert!(env.entries().is_empty());
}

#[test]
fn rename_group_leaves_the_base_sidecars_another_raw_at_the_new_name_would_share() {
    let env = Env::new("rename-group-shared", &CAPTURE_FILES);
    env.add("Sea.nef", "other raw");

    let result = env.rename_capture(&env.service(), "Sea");

    assert!(result.succeeded, "{:?}", result.error);
    let report = result.companions.expect("report");
    // `IMG_1.xmp` is listed by the group and goes, as with carrying off.
    let told = NEW_NAME.replace("IMG_1.xmp", "IMG_1.acr");
    assert_eq!(report_notice("en", &report), Some(told));
    assert_eq!(
        env.files(),
        [
            "IMG_1.acr",
            "Sea.cr2",
            "Sea.cr2.xmp",
            "Sea.jpg",
            "Sea.jpg.xmp",
            "Sea.nef",
            "Sea.xmp"
        ]
    );
}

#[test]
fn rename_beside_an_unopenable_raw_never_moves_or_hands_over_the_base_sidecar() {
    // (files beside `IMG_1.jpg` and `IMG_1.xmp`, new name, files afterwards, what the user is told)
    let cases: [(&str, &str, [&str; 3], &str); 3] = [
        // The sidecar is the PEF's: it stays with it.
        ("IMG_1.pef", "Sea.jpg", ["IMG_1.pef", "IMG_1.xmp", "Sea.jpg"], SHARED),
        // Under the new name the JPEG's sidecar would become the PEF's.
        ("Sea.pef", "Sea.jpg", ["IMG_1.xmp", "Sea.jpg", "Sea.pef"], NEW_NAME),
        // `Sea.pef.xmp` is the sidecar of the file `Sea.pef`.
        (
            "Sea.pef",
            "Sea.pef.jpg",
            ["IMG_1.xmp", "Sea.pef", "Sea.pef.jpg"],
            NEW_NAME,
        ),
    ];
    for (other, to, after, told) in cases {
        let env = Env::new(
            "rename-foreign-raw",
            &[("IMG_1.jpg", "photo"), ("IMG_1.xmp", "x"), (other, "raw")],
        );

        let result = env.rename(&env.service(), "IMG_1.jpg", to);

        assert!(result.succeeded, "{other} {to}: {:?}", result.error);
        assert_eq!(env.files(), after, "{other} {to}");
        let report = result.companions.expect("report");
        assert_eq!(report_notice("en", &report).as_deref(), Some(told), "{other} {to}");
    }
}
