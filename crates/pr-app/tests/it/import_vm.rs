//! Import from a card: the plan and the copies over a fake file system, and the command in the real view model.
//! Rust-only, no C# counterpart.

use crate::support;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::import::{
    CopyOutcome, ImportForm, ImportHost, ImportRun, ImportTally, PlanFailure, copy_job, plan_job, scan_job,
};
use pr_app::localization::import_texts as texts;
use pr_app::menus::model::MenuItemModel;
use pr_core::abstractions::{FileSystem, FormLogic, FormValue};
use pr_core::app_paths::AppPaths;
use pr_core::file_actions::journal::OperationJournal;
use pr_core::file_actions::service::FileActionService;
use pr_core::file_actions::undo::GateToken;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::output::import_plan::{DateScheme, DestinationProblem, ImportFailure, ImportSettings};
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_test_support::{FakeFileSystem, FakeRecycleBin, FsOp, HookFileSystem};
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

const CARD: &str = r"C:\card";
const LIBRARY: &str = r"C:\library";
const REPORT: &str = r"C:\appdata\import-report.txt";
/// The job name the view model runs the import on.
const IMPORT_JOB: &str = "PhotoReviewRs.Import";

struct Host {
    file_system: Arc<dyn FileSystem>,
    service: Arc<FileActionService>,
    /// File name to capture time.
    dates: Vec<(&'static str, DateTimeUtc)>,
    free: AtomicU64,
    stored: Mutex<ImportSettings>,
    /// The gate of the service held by "someone else" until the first wait.
    held: Mutex<Option<GateToken>>,
    waits: AtomicUsize,
    /// The reports asked to be kept.
    reports: Mutex<Vec<String>>,
    report_fails: AtomicBool,
}

impl Host {
    fn new(file_system: Arc<dyn FileSystem>, service: Arc<FileActionService>) -> Self {
        Self {
            file_system,
            service,
            dates: Vec::new(),
            free: AtomicU64::new(u64::MAX),
            stored: Mutex::new(ImportSettings::default()),
            held: Mutex::new(None),
            waits: AtomicUsize::new(0),
            reports: Mutex::new(Vec::new()),
            report_fails: AtomicBool::new(false),
        }
    }
}

impl ImportHost for Host {
    fn file_system(&self) -> Arc<dyn FileSystem> {
        Arc::clone(&self.file_system)
    }

    fn file_actions(&self) -> Arc<FileActionService> {
        Arc::clone(&self.service)
    }

    fn capture_date(&self, path: &str) -> Option<DateTimeUtc> {
        self.dates
            .iter()
            .find(|(name, _)| path.ends_with(name))
            .map(|&(_, date)| date)
    }

    fn to_local(&self, utc: DateTimeUtc) -> DateTimeUtc {
        utc
    }

    fn free_bytes(&self, _folder: &str) -> io::Result<u64> {
        Ok(self.free.load(Ordering::SeqCst))
    }

    fn load_settings(&self) -> ImportSettings {
        lock(&self.stored).clone()
    }

    fn save_settings(&self, settings: &ImportSettings) {
        *lock(&self.stored) = settings.clone();
    }

    fn save_report(&self, text: &str) -> io::Result<String> {
        if self.report_fails.load(Ordering::SeqCst) {
            return Err(io::Error::from(io::ErrorKind::StorageFull));
        }
        lock(&self.reports).push(text.to_owned());
        Ok(REPORT.to_owned())
    }

    fn wait_for_file_actions(&self, attempt: u32, _cancel: &CancelToken) -> bool {
        self.waits.fetch_add(1, Ordering::SeqCst);
        lock(&self.held).take();
        attempt < 3
    }
}

fn date(text: &str) -> DateTimeUtc {
    DateTimeUtc::parse_json(text).unwrap().0
}

fn settings(destination: &str, date_scheme: DateScheme) -> ImportSettings {
    ImportSettings {
        destination: destination.to_owned(),
        date_scheme,
        ..ImportSettings::default()
    }
}

/// A host over `disk` as `through` shows it.
fn host_over(disk: &Arc<FakeFileSystem>, through: Arc<dyn FileSystem>) -> Host {
    let paths = AppPaths::new(Path::new(r"C:\appdata"), None, false);
    let clock = disk.clock().clone();
    let journal = Arc::new(OperationJournal::new(&paths, Arc::clone(&through), clock.clone()));
    let service = Arc::new(FileActionService::new(
        journal,
        Arc::clone(&through),
        clock,
        Arc::new(FakeRecycleBin::new(Arc::clone(disk))),
    ));
    Host::new(through, service)
}

fn card(files: &[(&str, &str)]) -> Arc<FakeFileSystem> {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_dir(CARD);
    disk.add_dir(LIBRARY);
    for (path, data) in files {
        disk.add_file_at(path, data.as_bytes(), date("2026-03-05T10:00:00Z"));
    }
    disk
}

fn plain_host(disk: &Arc<FakeFileSystem>) -> Host {
    host_over(disk, disk.clone())
}

fn plan(host: &Host, settings: &ImportSettings) -> Result<ImportRun, PlanFailure> {
    let cancel = CancelToken::new();
    let (scan, _) = scan_job(host, CARD, &cancel).unwrap().unwrap();
    plan_job(host, scan, settings, &cancel)
}

fn run_all(host: &Host, mut run: ImportRun) -> ImportTally {
    let cancel = CancelToken::new();
    while let Some(item) = run.next_item().cloned() {
        run.record(copy_job(host, CARD, &item, true, &cancel));
    }
    run.finish()
}

fn import(host: &Host, settings: &ImportSettings) -> ImportTally {
    run_all(host, plan(host, settings).unwrap())
}

fn content(disk: &FakeFileSystem, path: &str) -> Option<String> {
    disk.file_content(path).map(|data| String::from_utf8(data).unwrap())
}

fn flat() -> ImportSettings {
    settings(LIBRARY, DateScheme::None)
}

#[test]
fn an_equal_name_and_size_with_other_content_is_copied_under_another_name() {
    let disk = card(&[
        (r"C:\card\IMG_1.jpg", "card"),
        (r"C:\card\IMG_2.jpg", "same"),
        (r"C:\library\IMG_1.jpg", "kept"),
        (r"C:\library\IMG_2.jpg", "same"),
    ]);
    let host = plain_host(&disk);
    let tally = import(&host, &flat());
    assert_eq!((tally.copied, tally.already_there), (1, 1));
    assert_eq!(
        tally.renamed,
        [(r"C:\card\IMG_1.jpg".to_owned(), "IMG_1-2.jpg".to_owned())]
    );
    assert_eq!(content(&disk, r"C:\library\IMG_1.jpg").as_deref(), Some("kept"));
    assert_eq!(content(&disk, r"C:\library\IMG_1-2.jpg").as_deref(), Some("card"));

    // A second import of the same card copies nothing.
    let again = import(&host, &flat());
    assert_eq!((again.copied, again.already_there), (0, 2));
    assert_eq!(disk.count(FsOp::Delete), 0);
    assert_eq!(disk.count(FsOp::Move), 0);
    assert_eq!(content(&disk, r"C:\card\IMG_1.jpg").as_deref(), Some("card"));
}

#[test]
fn two_source_files_of_one_name_are_both_kept_unless_equal() {
    let disk = card(&[
        (r"C:\card\100\IMG.jpg", "one"),
        (r"C:\card\101\IMG.jpg", "two"),
        (r"C:\card\102\IMG.jpg", "one"),
    ]);
    let tally = import(&plain_host(&disk), &flat());
    assert_eq!((tally.copied, tally.already_there), (2, 1));
    assert_eq!(content(&disk, r"C:\library\IMG.jpg").as_deref(), Some("one"));
    assert_eq!(content(&disk, r"C:\library\IMG-2.jpg").as_deref(), Some("two"));
}

#[test]
fn sidecars_go_with_their_photo_and_the_rest_is_reported() {
    let disk = card(&[
        (r"C:\card\IMG_1.CR2", "raw"),
        (r"C:\card\IMG_1.JPG", "jpg"),
        (r"C:\card\IMG_1.xmp", "xmp"),
        (r"C:\card\IMG_2.jpg", "two"),
        (r"C:\card\IMG_2.jpg.xmp", "own"),
        (r"C:\card\note.THM", "thm"),
        (r"C:\card\lonely.xmp", "no photo"),
    ]);
    let tally = import(&plain_host(&disk), &flat());
    assert_eq!(tally.copied, 5);
    for name in ["IMG_1.CR2", "IMG_1.JPG", "IMG_1.xmp", "IMG_2.jpg", "IMG_2.jpg.xmp"] {
        assert!(content(&disk, &format!(r"C:\library\{name}")).is_some(), "{name}");
    }
    assert_eq!(tally.not_copied, [(".thm".to_owned(), 1), (".xmp".to_owned(), 1)]);
    let english = texts::report("en", &tally, true);
    assert!(english.contains(".thm: 1"), "{english}");
    assert!(english.contains("The card was not changed."), "{english}");
    let vietnamese = texts::report("vi", &tally, true);
    assert!(vietnamese.contains("Không chép, theo loại:"), "{vietnamese}");
    assert!(vietnamese.contains("Thẻ nhớ không bị thay đổi."), "{vietnamese}");
}

#[test]
fn a_stem_of_another_shot_renames_the_whole_unit() {
    let disk = card(&[
        (r"C:\card\IMG_1.JPG", "new shot"),
        (r"C:\card\IMG_1.xmp", "new look"),
        (r"C:\library\IMG_1.CR2", "old shot"),
    ]);
    let tally = import(&plain_host(&disk), &flat());
    assert_eq!(tally.copied, 2);
    assert_eq!(content(&disk, r"C:\library\IMG_1-2.JPG").as_deref(), Some("new shot"));
    assert_eq!(content(&disk, r"C:\library\IMG_1-2.xmp").as_deref(), Some("new look"));
    assert_eq!(content(&disk, r"C:\library\IMG_1.JPG"), None);
}

#[test]
fn a_different_sidecar_beside_the_same_photo_is_kept_and_reported() {
    let disk = card(&[
        (r"C:\card\a.jpg", "photo"),
        (r"C:\card\a.xmp", "card"),
        (r"C:\library\a.jpg", "photo"),
        (r"C:\library\a.xmp", "mine"),
    ]);
    let tally = import(&plain_host(&disk), &flat());
    assert_eq!((tally.copied, tally.already_there), (0, 1));
    assert_eq!(
        tally.failed,
        [(r"C:\card\a.xmp".to_owned(), ImportFailure::SidecarDiffers)]
    );
    assert_eq!(content(&disk, r"C:\library\a.xmp").as_deref(), Some("mine"));
}

#[test]
fn the_date_folder_takes_the_capture_date_and_else_the_file_time() {
    let disk = card(&[(r"C:\card\a.jpg", "a"), (r"C:\card\b.jpg", "b")]);
    let mut host = plain_host(&disk);
    host.dates = vec![("a.jpg", date("2025-12-31T23:00:00Z"))];
    let tally = import(&host, &settings(LIBRARY, DateScheme::Day));
    assert_eq!(tally.used_file_time, 1);
    assert!(content(&disk, r"C:\library\2025-12-31\a.jpg").is_some());
    assert!(content(&disk, r"C:\library\2026-03-05\b.jpg").is_some());

    let nested = import(&host, &settings(LIBRARY, DateScheme::YearDay));
    assert_eq!(nested.copied, 2);
    assert!(content(&disk, r"C:\library\2025\2025-12-31\a.jpg").is_some());
}

#[test]
fn hidden_folders_and_links_are_not_entered_and_sub_folders_can_be_left_out() {
    let disk = card(&[
        (r"C:\card\a.jpg", "a"),
        (r"C:\card\sub\b.jpg", "b"),
        (r"C:\card\hidden\c.jpg", "c"),
        (r"C:\card\link\d.jpg", "d"),
    ]);
    disk.set_hidden(r"C:\card\hidden");
    disk.set_real_path(r"C:\card\link", r"C:\elsewhere");
    let host = plain_host(&disk);
    let (scan, _) = scan_job(&host, CARD, &CancelToken::new()).unwrap().unwrap();
    assert_eq!(scan.candidates(true), (2, 2));
    assert_eq!(scan.candidates(false), (1, 1));
    let mut skipped = scan.skipped.clone();
    skipped.sort();
    assert_eq!(skipped, [r"C:\card\hidden", r"C:\card\link"]);
    let top_only = ImportSettings {
        subfolders: false,
        ..flat()
    };
    assert_eq!(import(&host, &top_only).copied, 1);
}

#[test]
fn a_destination_inside_the_source_and_a_full_disk_copy_nothing() {
    let disk = card(&[(r"C:\card\a.jpg", "four")]);
    let host = plain_host(&disk);
    assert_eq!(
        plan(&host, &settings(r"C:\card\out", DateScheme::None)).unwrap_err(),
        PlanFailure::Destination(DestinationProblem::InsideSource)
    );
    host.free.store(3, Ordering::SeqCst);
    assert_eq!(
        plan(&host, &flat()).unwrap_err(),
        PlanFailure::NotEnoughSpace { needed: 4, free: 3 }
    );
    assert_eq!(disk.count(FsOp::Copy), 0);
}

#[test]
fn a_failed_copy_is_reported_per_file_and_the_rest_goes_on() {
    let disk = card(&[
        (r"C:\card\a.jpg", "a"),
        (r"C:\card\b.jpg", "b"),
        (r"C:\card\c.jpg", "a"),
    ]);
    disk.fail(FsOp::Copy, r"C:\card\a.jpg", io::ErrorKind::StorageFull);
    let tally = import(&plain_host(&disk), &flat());
    assert_eq!(tally.copied, 2);
    assert_eq!(tally.failed.len(), 1);
    assert_eq!(tally.failed[0].0, r"C:\card\a.jpg");
    assert_eq!(disk.count(FsOp::Copy), 3);
}

#[test]
fn a_duplicate_of_a_file_that_failed_is_not_reported_as_there() {
    let disk = card(&[(r"C:\card\1\a.jpg", "a"), (r"C:\card\2\a.jpg", "a")]);
    disk.fail(FsOp::Copy, r"C:\card\1\a.jpg", io::ErrorKind::Other);
    let tally = import(&plain_host(&disk), &flat());
    assert_eq!(tally.already_there, 0);
    assert_eq!(
        tally.failed.last(),
        Some(&(r"C:\card\2\a.jpg".to_owned(), ImportFailure::DuplicateOfFailed))
    );
}

#[test]
fn a_card_that_is_gone_fails_the_rest_without_trying_them() {
    let disk = card(&[(r"C:\card\a.jpg", "a"), (r"C:\card\b.jpg", "b")]);
    let host = plain_host(&disk);
    let mut run = plan(&host, &flat()).unwrap();
    disk.fail(FsOp::Copy, r"C:\card\a.jpg", io::ErrorKind::NotFound);
    let item = run.next_item().cloned().unwrap();
    // The source folder asked about is not there.
    run.record(copy_job(&host, r"C:\pulled", &item, true, &CancelToken::new()));
    assert_eq!(run.next_item(), None);
    let tally = run.finish();
    assert_eq!(
        tally.failed,
        [
            (r"C:\card\a.jpg".to_owned(), ImportFailure::SourceGone),
            (r"C:\card\b.jpg".to_owned(), ImportFailure::SourceGone),
        ]
    );
    assert_eq!(disk.count(FsOp::Copy), 1);
}

#[test]
fn a_copy_that_reads_back_differently_fails_and_stays() {
    let disk = card(&[(r"C:\card\a.jpg", "good")]);
    let hooks = Arc::new(HookFileSystem::new(disk.clone()));
    let spoiled = disk.clone();
    hooks.set_open_read_hook(Some(Arc::new(move |path: &Path| {
        if path == Path::new(r"C:\library\a.jpg") {
            spoiled.add_file(path, b"bad!");
        }
        None
    })));
    let tally = import(&host_over(&disk, hooks), &flat());
    assert_eq!(tally.copied, 0);
    assert_eq!(
        tally.failed,
        [(
            r"C:\card\a.jpg".to_owned(),
            ImportFailure::Differs(r"C:\library\a.jpg".to_owned())
        )]
    );
    assert_eq!(content(&disk, r"C:\library\a.jpg").as_deref(), Some("bad!"));
}

#[test]
fn a_copy_that_cannot_be_read_back_is_named_even_when_the_card_is_gone() {
    let disk = card(&[(r"C:\card\a.jpg", "a"), (r"C:\card\b.jpg", "b")]);
    let hooks = Arc::new(HookFileSystem::new(disk.clone()));
    hooks.set_open_read_hook(Some(Arc::new(|path: &Path| {
        (path == Path::new(r"C:\library\a.jpg")).then(|| io::Error::other("locked"))
    })));
    let host = host_over(&disk, hooks);
    let mut run = plan(&host, &flat()).unwrap();
    let item = run.next_item().cloned().unwrap();
    // The source folder asked about is not there.
    run.record(copy_job(&host, r"C:\pulled", &item, true, &CancelToken::new()));
    let tally = run.finish();
    let unverified = ImportFailure::Unverified {
        copy: r"C:\library\a.jpg".to_owned(),
        error: "locked".to_owned(),
    };
    assert_eq!(
        tally.failed,
        [
            (r"C:\card\a.jpg".to_owned(), unverified),
            (r"C:\card\b.jpg".to_owned(), ImportFailure::SourceGone),
        ]
    );
    let english = texts::report("en", &tally, true);
    assert!(english.contains(r"check C:\library\a.jpg"), "{english}");
    let vietnamese = texts::report("vi", &tally, true);
    assert!(vietnamese.contains(r"hãy xem C:\library\a.jpg"), "{vietnamese}");
}

#[test]
fn photos_left_in_sub_folders_are_counted_in_the_report() {
    let disk = card(&[
        (r"C:\card\a.jpg", "a"),
        (r"C:\card\sub\b.jpg", "b"),
        (r"C:\card\sub\c.jpg", "c"),
    ]);
    let top_only = ImportSettings {
        subfolders: false,
        ..flat()
    };
    let tally = import(&plain_host(&disk), &top_only);
    assert_eq!((tally.copied, tally.left_in_subfolders), (1, 2));
    let english = texts::report("en", &tally, true);
    assert!(english.contains("In sub-folders, not imported: 2"), "{english}");
    let vietnamese = texts::report("vi", &tally, true);
    assert!(vietnamese.contains("Trong thư mục con, không nhập: 2"), "{vietnamese}");

    let all = import(&plain_host(&disk), &flat());
    assert_eq!(all.left_in_subfolders, 0);
}

#[test]
fn a_busy_file_action_service_is_waited_for() {
    let disk = card(&[(r"C:\card\a.jpg", "a")]);
    let host = plain_host(&disk);
    let run = plan(&host, &flat()).unwrap();
    *lock(&host.held) = host.service.try_begin();
    let tally = run_all(&host, run);
    assert_eq!(tally.copied, 1);
    assert_eq!(host.waits.load(Ordering::SeqCst), 1);
}

#[test]
fn the_form_needs_a_destination_and_gives_the_settings() {
    let disk = card(&[(r"C:\card\a.jpg", "a"), (r"C:\card\sub\b.jpg", "b")]);
    let (scan, _) = scan_job(&plain_host(&disk), CARD, &CancelToken::new())
        .unwrap()
        .unwrap();
    let form = ImportForm::new("en", &scan, ImportSettings::default());
    let mut values = form.initial();
    assert_eq!(
        form.state(&values).error.as_deref(),
        Some("Choose the folder to copy to.")
    );
    values.set("destination", FormValue::Text(LIBRARY.to_owned()));
    values.set("date", FormValue::Choice(2));
    values.set("subfolders", FormValue::Check(false));
    let state = form.state(&values);
    assert_eq!(state.error, None);
    assert_eq!(state.notes[0].1, "1 photo and video file, 0.1 MB");
    assert_eq!(
        form.settings(&values),
        ImportSettings {
            destination: LIBRARY.to_owned(),
            date_scheme: DateScheme::YearDay,
            subfolders: false,
            verify: true,
        }
    );
    let vietnamese = ImportForm::new("vi", &scan, ImportSettings::default());
    assert_eq!(vietnamese.accept_label(), "Nhập");
}

// ---- the view model ---------------------------------------------------------------------------------------------------------

struct Rig {
    env: MainEnv,
    card: PathBuf,
    library: PathBuf,
    host: Arc<Host>,
}

impl Rig {
    fn new(names: &[&str]) -> Self {
        Self::with_options(names, EnvOptions::default())
    }

    fn with_options(names: &[&str], options: EnvOptions) -> Self {
        let mut env = MainEnv::with_options(options);
        let card = env.root.join("card");
        let library = env.root.join("library");
        std::fs::create_dir_all(&card).unwrap();
        for name in names {
            std::fs::write(card.join(name), name.as_bytes()).unwrap();
        }
        let host = Arc::new(Host::new(Arc::new(PhysicalFileSystem), Arc::clone(&env.service)));
        env.vm.set_import_host(host.clone());
        env.dialog.confirm_answer.store(false, Ordering::SeqCst);
        Self {
            env,
            card,
            library,
            host,
        }
    }

    fn start(&mut self) {
        let settings = settings(&self.library.to_string_lossy(), DateScheme::None);
        let card = self.card.to_string_lossy().into_owned();
        self.env.vm.import_from(card, Some(settings));
    }

    /// Runs the scan and the plan; the first copy job is queued.
    fn run_to_first_copy(&mut self) {
        for _ in 0..2 {
            assert!(self.env.runner.run_tagged(IMPORT_JOB));
            self.env.pump();
        }
        assert_eq!(self.env.runner.count_of(IMPORT_JOB), 1);
    }

    fn copied(&self) -> usize {
        std::fs::read_dir(&self.library).map_or(0, Iterator::count)
    }
}

fn ids(menu: &[MenuItemModel]) -> Vec<String> {
    menu.iter()
        .flat_map(|item| std::iter::once(item.id.clone()).chain(ids(&item.children)))
        .collect()
}

#[test]
fn an_import_copies_reports_and_leaves_the_card_and_undo_alone() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    assert!(ids(&rig.env.vm.feature_menu()).contains(&"Feature.Import.Start".to_owned()));
    rig.start();
    assert!(ids(&rig.env.vm.feature_menu()).contains(&"Feature.Import.Cancel".to_owned()));
    rig.env.settle();
    assert_eq!(rig.copied(), 2);
    let confirmations = lock(&rig.env.dialog.confirmations).clone();
    assert_eq!(confirmations.len(), 1);
    assert!(confirmations[0].1.starts_with("Copied: 2\n"), "{}", confirmations[0].1);
    assert!(lock(&rig.host.reports).is_empty());
    assert!(
        confirmations[0].1.ends_with("Open the folder?"),
        "{}",
        confirmations[0].1
    );

    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(rig.copied(), 2);
    assert!(rig.card.join("a.jpg").exists() && rig.card.join("b.jpg").exists());
}

#[test]
fn a_cancel_ends_after_the_current_file() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg", "c.jpg"]);
    rig.start();
    rig.run_to_first_copy();
    assert!(rig.env.vm.cancel_features());
    rig.env.settle();
    assert_eq!(rig.copied(), 1);
    let confirmations = lock(&rig.env.dialog.confirmations).clone();
    assert!(
        confirmations[0].1.contains("Not processed after the cancel: 2"),
        "{}",
        confirmations[0].1
    );
}

#[test]
fn a_window_close_waits_for_the_current_file_and_asks_nothing() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    rig.start();
    rig.run_to_first_copy();
    assert!(rig.env.vm.defer_close_for_file_action());
    rig.env.settle();
    assert_eq!(rig.copied(), 1);
    assert!(lock(&rig.env.dialog.confirmations).is_empty());
}

#[test]
fn a_cancelled_copy_outcome_counts_the_file_as_not_processed() {
    let disk = card(&[(r"C:\card\a.jpg", "a")]);
    let host = plain_host(&disk);
    let mut run = plan(&host, &flat()).unwrap();
    run.record(CopyOutcome::Canceled);
    assert_eq!(run.finish().not_processed, 1);
}

#[test]
fn a_card_whose_photos_are_all_in_a_hidden_folder_does_not_look_empty() {
    let disk = card(&[(r"C:\card\DCIM\a.jpg", "a"), (r"C:\card\index.dat", "i")]);
    disk.set_hidden(r"C:\card\DCIM");
    let mut env = MainEnv::with_options(EnvOptions::default());
    env.vm.set_import_host(Arc::new(plain_host(&disk)));
    env.vm.import_from(CARD.to_owned(), Some(flat()));
    env.settle();
    assert_eq!(env.vm.status_text(), texts::nothing_found("en"));
    let messages = lock(&env.dialog.messages).clone();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].1.contains(r"C:\card\DCIM"), "{}", messages[0].1);
    assert!(messages[0].1.contains(".dat: 1"), "{}", messages[0].1);
    assert_eq!(disk.count(FsOp::Copy), 0);
    let logged = env.log.entries();
    assert!(
        logged
            .iter()
            .any(|(_, text)| text == "Import did not search 1 folder(s)")
    );
    assert!(logged.iter().all(|(_, text)| !text.contains(CARD)), "{logged:?}");
}

#[test]
fn what_waits_for_the_gate_runs_between_two_copies() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    let file = rig.env.root.join("data").join("collections.json");
    let store = Arc::new(CollectionStore::new(Arc::new(PhysicalFileSystem), file));
    rig.env.vm.set_collection_store(store);
    let (album, _) = rig.env.images("album", &["1.jpg"]);
    rig.env.open(&album);
    rig.start();
    rig.run_to_first_copy();

    rig.env.vm.toggle_quick_collection();
    assert_eq!(rig.env.runner.count_of("collections"), 0, "the copy holds the gate");
    assert!(rig.env.runner.run_tagged(IMPORT_JOB));
    rig.env.pump();
    rig.env.scheduler.run_pending();
    rig.env.pump();

    assert_eq!(rig.env.runner.count_of("collections"), 1);
    assert_eq!(rig.env.runner.count_of(IMPORT_JOB), 1, "the next copy is queued");
    assert_eq!(
        rig.env.runner.position_not_in(&[IMPORT_JOB]),
        Some(0),
        "and behind the collection write"
    );
    rig.env.settle();
    assert_eq!(rig.copied(), 2);
}

/// Nine card files whose names are taken by other content: nine renames, one more than a list shows.
fn taken_names(options: EnvOptions) -> Rig {
    let names: Vec<String> = (0..9).map(|number| format!("{number}.jpg")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let rig = Rig::with_options(&names, options);
    std::fs::create_dir_all(&rig.library).unwrap();
    for name in &names {
        std::fs::write(rig.library.join(name), "other").unwrap();
    }
    rig
}

fn disabled_log() -> EnvOptions {
    EnvOptions {
        log_disabled: true,
        ..EnvOptions::default()
    }
}

fn assert_holds_all_renames(reports: &[String], count: usize) {
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].matches(".jpg \u{2192} ").count(), count, "{}", reports[0]);
    assert!(!reports[0].contains(" more"), "{}", reports[0]);
}

#[test]
fn long_lists_are_kept_in_a_report_file_with_logging_off() {
    let mut rig = taken_names(disabled_log());
    rig.start();
    rig.env.settle();
    let confirmations = lock(&rig.env.dialog.confirmations).clone();
    assert_eq!(confirmations.len(), 1);
    assert!(confirmations[0].1.contains("and 1 more"), "{}", confirmations[0].1);
    assert!(confirmations[0].1.contains(REPORT), "{}", confirmations[0].1);
    let reports = lock(&rig.host.reports).clone();
    assert_holds_all_renames(&reports, 9);
    let last = rig.card.join("8.jpg").to_string_lossy().into_owned();
    assert!(reports[0].contains(&last), "{}", reports[0]);
}

#[test]
fn a_window_close_still_keeps_the_failures_with_logging_off() {
    let mut rig = Rig::with_options(&["a.jpg", "a.xmp", "b.jpg", "c.jpg"], disabled_log());
    std::fs::create_dir_all(&rig.library).unwrap();
    std::fs::write(rig.library.join("a.jpg"), "a.jpg").unwrap();
    std::fs::write(rig.library.join("a.xmp"), "mine").unwrap();
    rig.start();
    rig.run_to_first_copy();
    assert!(rig.env.vm.defer_close_for_file_action());
    rig.env.settle();
    assert!(lock(&rig.env.dialog.confirmations).is_empty());
    let reports = lock(&rig.host.reports).clone();
    assert_eq!(reports.len(), 1);
    let failed = rig.card.join("a.xmp").to_string_lossy().into_owned();
    assert!(reports[0].contains(&failed), "{}", reports[0]);
    assert!(
        reports[0].contains("Not processed after the cancel: 1"),
        "{}",
        reports[0]
    );
}

#[test]
fn a_report_that_cannot_be_saved_is_shown_uncut() {
    let mut rig = taken_names(disabled_log());
    rig.host.report_fails.store(true, Ordering::SeqCst);
    rig.start();
    rig.env.settle();
    let confirmations = lock(&rig.env.dialog.confirmations).clone();
    let text = &confirmations[0].1;
    assert_eq!(text.matches(".jpg \u{2192} ").count(), 9, "{text}");
    assert!(text.contains("The full report could not be saved"), "{text}");
}

#[test]
fn the_log_of_an_import_counts_and_names_no_file() {
    let tally = ImportTally {
        renamed: vec![(r"C:\card\a.jpg".to_owned(), "a-2.jpg".to_owned())],
        failed: vec![
            (r"C:\card\b.jpg".to_owned(), ImportFailure::NoFreeName),
            (r"C:\card\c.jpg".to_owned(), ImportFailure::NoFreeName),
            (
                r"C:\card\d.jpg".to_owned(),
                ImportFailure::Differs(r"C:\library\d.jpg".to_owned()),
            ),
            (
                r"C:\card\e.jpg".to_owned(),
                ImportFailure::Copy(r"cannot write C:\library\e.jpg".to_owned()),
            ),
        ],
        unreadable: vec![(r"C:\card\deep".to_owned(), "access denied".to_owned())],
        skipped_folders: vec![r"C:\card\hidden".to_owned()],
        ..ImportTally::default()
    };

    let lines = texts::log_lines(&tally);

    assert!(
        lines.contains(&"Import failed for 2 file(s): no free name".to_owned()),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"Import could not read 1 item(s): access denied".to_owned()),
        "{lines:?}"
    );
    for name in ["card", "library", "a.jpg", "a-2", "deep", "hidden"] {
        assert!(lines.iter().all(|line| !line.contains(name)), "{name}: {lines:?}");
    }
}

#[test]
fn a_photo_that_fails_holds_back_its_sidecars() {
    let disk = card(&[
        (r"C:\card\a.jpg", "a"),
        (r"C:\card\a.xmp", "look"),
        (r"C:\card\b.jpg", "b"),
        (r"C:\card\b.xmp", "other"),
    ]);
    disk.fail(FsOp::Copy, r"C:\card\a.jpg", io::ErrorKind::StorageFull);
    let tally = import(&plain_host(&disk), &flat());
    assert_eq!(content(&disk, r"C:\library\a.xmp"), None);
    assert_eq!(content(&disk, r"C:\library\b.xmp").as_deref(), Some("other"));
    assert_eq!(tally.copied, 2);
    assert_eq!(tally.failed.len(), 2);
    assert_eq!(tally.failed[1].0, r"C:\card\a.xmp");
}

#[test]
fn a_failed_jpeg_does_not_hold_back_the_sidecar_of_its_raw() {
    let disk = card(&[
        (r"C:\card\a.cr3", "raw"),
        (r"C:\card\a.jpg", "jpeg"),
        (r"C:\card\a.xmp", "look"),
        (r"C:\card\a.jpg.xmp", "jpeg look"),
    ]);
    disk.fail(FsOp::Copy, r"C:\card\a.jpg", io::ErrorKind::StorageFull);
    let tally = import(&plain_host(&disk), &flat());
    assert_eq!(content(&disk, r"C:\library\a.xmp").as_deref(), Some("look"));
    assert_eq!(content(&disk, r"C:\library\a.jpg.xmp"), None);
    assert_eq!(tally.failed.len(), 2);
}

#[test]
fn a_sidecar_of_a_duplicate_of_a_failed_photo_is_held_back() {
    let disk = card(&[
        (r"C:\card\1\a.jpg", "a"),
        (r"C:\card\2\a.jpg", "a"),
        (r"C:\card\2\a.xmp", "look"),
    ]);
    disk.fail(FsOp::Copy, r"C:\card\1\a.jpg", io::ErrorKind::Other);
    let tally = import(&plain_host(&disk), &flat());
    assert_eq!(content(&disk, r"C:\library\a.xmp"), None);
    assert!(
        tally
            .failed
            .contains(&(r"C:\card\2\a.xmp".to_owned(), ImportFailure::PhotoFailed)),
        "{:?}",
        tally.failed
    );
    assert!(texts::report("vi", &tally, true).contains("không chép vì ảnh đi cùng chưa chép được"));
}
