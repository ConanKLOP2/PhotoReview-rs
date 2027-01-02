//! Rating, flag and label commands of `MainViewModel` over the real sidecar writer on files under a `TempRoot`
//! (`docs/LIGHTROOM-PLAN.md`, R5a). Rust-only, no C# counterpart. A held "metadata-write" job is a write still on its way.

use crate::support;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::export::{ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::coordinators::metadata::{
    MetadataCoordinator, MetadataFailure, MetadataWriter, RatingStore, SettingsMetadataWriter, SidecarMetadataWriter,
};
use pr_app::coordinators::zoom_detail::{BackgroundJob, BackgroundRunner};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::feature_texts::{self, FeatureText, ValueText};
use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock, UiAction};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::metadata::{
    BackupStore, Flag, Label, LabelNames, Rating, Replaced, SidecarWriter, TargetRefusal, XmpChange, XmpMetadata, read,
};
use pr_core::model::RawPairMode;
use pr_core::sync::CancelToken;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

const WRITE: &str = "metadata-write";

// ---- fixture ----------------------------------------------------------------------------------------------------------------

/// `ReplaceFileW` in miniature (two renames), on files of the test root only.
struct RenameReplacer;

impl FileReplacer for RenameReplacer {
    fn is_read_only(&self, path: &Path) -> io::Result<bool> {
        Ok(std::fs::metadata(path)?.permissions().readonly())
    }

    fn replace(&self, target: &Path, replacement: &Path, displaced: &Path) -> io::Result<()> {
        std::fs::rename(target, displaced)?;
        std::fs::rename(replacement, target)
    }
}

/// The production writer, with a record of the calls and switches to fail or panic.
struct Recorder {
    real: SidecarMetadataWriter,
    calls: Mutex<Vec<(String, XmpChange)>>,
    fail: AtomicBool,
    panic_once: AtomicBool,
    /// Reads answer from the disk; off, the known values stay.
    reads: AtomicBool,
}

impl Recorder {
    fn new(backups: PathBuf) -> Arc<Self> {
        let file_system: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
        let store = BackupStore::new(Arc::clone(&file_system), backups, 16 * 1024 * 1024);
        let writer = SidecarWriter::new(
            Arc::clone(&file_system),
            Arc::new(RenameReplacer),
            Arc::new(SystemClock),
            store,
        );
        Arc::new(Self {
            real: SidecarMetadataWriter::new(file_system, writer, Box::new(LabelNames::default)),
            calls: Mutex::new(Vec::new()),
            fail: AtomicBool::new(false),
            panic_once: AtomicBool::new(false),
            reads: AtomicBool::new(false),
        })
    }

    /// `(file name, change)` of every call, in order.
    fn calls(&self) -> Vec<(String, XmpChange)> {
        lock(&self.calls)
            .iter()
            .map(|(photo, change)| (MainEnv::leaf(photo), change.clone()))
            .collect()
    }
}

impl MetadataWriter for Recorder {
    fn write(
        &self,
        photo: &str,
        change: &XmpChange,
        expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        lock(&self.calls).push((photo.to_owned(), change.clone()));
        assert!(!self.panic_once.swap(false, Ordering::SeqCst), "scripted panic");
        if self.fail.load(Ordering::SeqCst) {
            return Err(MetadataFailure::Folder(io::Error::other("scripted failure")));
        }
        self.real.write(photo, change, expected)
    }

    fn read(&self, photo: &str) -> Option<XmpMetadata> {
        self.reads
            .load(Ordering::SeqCst)
            .then(|| self.real.read(photo))
            .flatten()
    }
}

struct Rig {
    env: MainEnv,
    writer: Arc<Recorder>,
    folder: String,
}

impl Rig {
    /// A folder holding `files`, opened, with rating on. RAW support is off unless `raw_pairs` groups JPEG and RAW.
    fn with(files: &[&str], options: EnvOptions) -> Self {
        let mut env = MainEnv::with_options(options);
        let writer = Recorder::new(env.root.join("xmp-backup"));
        env.vm.set_metadata_writer(writer.clone(), true);
        let (folder, _) = env.images("album", files);
        env.open(&folder);
        Self { env, writer, folder }
    }

    /// Three JPEGs that each have a same-name RAW on disk, so each can be rated; only the JPEGs are listed.
    fn new() -> Self {
        Self::with(&["1.jpg", "1.cr3", "2.jpg", "2.cr3", "3.jpg", "3.cr3"], no_raw())
    }

    fn path(&self, name: &str) -> String {
        Path::new(&self.folder).join(name).to_string_lossy().into_owned()
    }

    fn exists(&self, name: &str) -> bool {
        Path::new(&self.path(name)).exists()
    }

    /// What `<folder>\<name>` says, `None` when there is no such sidecar.
    fn sidecar(&self, name: &str) -> Option<XmpMetadata> {
        let bytes = std::fs::read(self.path(name)).ok()?;
        Some(read(&bytes, &LabelNames::default()).unwrap())
    }

    fn stars(&self, name: &str) -> Option<u8> {
        self.sidecar(name)?.rating.map(Rating::stars)
    }

    fn shown_stars(&self, name: &str) -> Option<u8> {
        self.env.vm.metadata_value(&self.path(name)).rating.map(Rating::stars)
    }

    fn rate(&mut self, stars: u8) {
        self.env.vm.apply_metadata(rating(stars), false);
    }

    fn rate_and_next(&mut self, stars: u8) {
        self.env.vm.apply_metadata(rating(stars), true);
    }

    /// Everything but the metadata writes.
    fn settle_holding_writes(&mut self) {
        self.env
            .settle_holding("everything but the writes", &[WRITE], |_| false);
    }

    /// Everything but the file operation.
    fn settle_holding_action(&mut self) {
        self.env
            .settle_holding("everything but the file operation", &["FileAction"], |_| false);
    }

    fn current(&self) -> String {
        self.env
            .vm
            .catalog()
            .current()
            .map(|entry| MainEnv::leaf(entry.path()))
            .unwrap_or_default()
    }
}

fn no_raw() -> EnvOptions {
    EnvOptions {
        settings: Box::new(|settings| settings.raw_support_enabled = false),
        ..EnvOptions::default()
    }
}

fn grouped_pairs() -> EnvOptions {
    EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        ..EnvOptions::default()
    }
}

fn rating(stars: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(stars).unwrap())
}

fn flag_waiter() -> (Arc<AtomicBool>, UiAction) {
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);
    (ran, Box::new(move || flag.store(true, Ordering::SeqCst)))
}

// ---- keys, target, queue ----------------------------------------------------------------------------------------------------

#[test]
fn ten_fast_keys_write_only_the_last_value() {
    let mut rig = Rig::new();
    for stars in [1, 2, 3, 4, 5, 0, 1, 2, 4, 3] {
        rig.rate(stars);
    }
    assert_eq!(rig.shown_stars("1.jpg"), Some(3), "shown before anything is written");
    assert_eq!(rig.stars("1.xmp"), None, "nothing is written on the UI thread");
    assert_eq!(rig.env.runner.count_of(WRITE), 1, "one worker job");

    rig.env.settle();

    assert_eq!(rig.writer.calls(), vec![("1.jpg".to_owned(), rating(3))]);
    assert_eq!(rig.stars("1.xmp"), Some(3));
    assert_eq!(rig.shown_stars("1.jpg"), Some(3));
}

#[test]
fn one_value_waits_per_photo_and_field_in_the_order_of_the_last_key() {
    let mut rig = Rig::new();
    let label = XmpChange::Label(Some(Label::Green));
    let pick = XmpChange::Flag(Flag::Picked);
    rig.rate(1);
    rig.env.vm.apply_metadata(label.clone(), false);
    rig.env.vm.apply_metadata(pick.clone(), false);
    rig.rate(5);

    rig.env.settle();

    let calls: Vec<XmpChange> = rig.writer.calls().into_iter().map(|(_, change)| change).collect();
    assert_eq!(calls, vec![label, pick, rating(5)]);
    let saved = rig.sidecar("1.xmp").unwrap();
    assert_eq!(saved.rating, Rating::new(5));
    assert_eq!(saved.flag, Some(Flag::Picked));
    assert_eq!(saved.label, Some(Label::Green));
    assert_eq!(rig.env.vm.metadata_value(&rig.path("1.jpg")), saved);
}

#[test]
fn the_target_is_fixed_at_the_key_and_the_next_photo_shows_before_any_write() {
    let mut rig = Rig::new();
    let command = ReviewCommand::metadata(&rating(5), true).unwrap();
    rig.env.vm.apply_metadata_command(command);

    rig.settle_holding_writes();

    assert_eq!(rig.current(), "2.jpg");
    assert_eq!(rig.stars("1.xmp"), None);
    rig.env.settle();
    assert_eq!(rig.stars("1.xmp"), Some(5));
    assert_eq!(rig.stars("2.xmp"), None);
    assert_eq!(rig.shown_stars("2.jpg"), None);
}

#[test]
fn a_folder_change_never_drops_an_accepted_write() {
    let mut rig = Rig::new();
    let (other, _) = rig.env.images("other", &["x.jpg"]);
    rig.rate(4);

    rig.env.vm.open_folder(&other, None).unwrap();
    rig.settle_holding_writes();
    assert_eq!(rig.current(), "x.jpg");
    assert_eq!(rig.stars("1.xmp"), None);

    rig.env.settle();
    assert_eq!(rig.stars("1.xmp"), Some(4));
}

#[test]
fn a_raw_and_its_jpeg_show_one_value() {
    let mut rig = Rig::new();
    rig.rate(2);
    assert_eq!(rig.shown_stars("1.cr3"), Some(2));
    rig.env.settle();
    assert_eq!(rig.shown_stars("1.cr3"), Some(2));
    assert_eq!(rig.shown_stars("2.cr3"), None);
}

#[test]
fn switched_off_or_without_a_writer_a_key_does_nothing() {
    let mut env = MainEnv::with_options(no_raw());
    let (folder, _) = env.images("album", &["1.jpg", "1.cr3", "2.jpg"]);
    env.open(&folder);
    assert!(!env.vm.rating_enabled());
    env.vm.set_rating_enabled(true);
    assert!(!env.vm.rating_enabled(), "no writer");
    assert!(env.vm.apply_metadata(rating(5), true).is_empty());

    let writer = Recorder::new(env.root.join("xmp-backup"));
    env.vm.set_metadata_writer(writer.clone(), false);
    assert!(!env.vm.rating_enabled());
    assert!(env.vm.apply_metadata(rating(5), true).is_empty());
    env.settle();
    assert_eq!(env.vm.current_index(), 0);
    assert!(writer.calls().is_empty());

    env.vm.set_rating_enabled(true);
    assert!(env.vm.rating_enabled());
    env.vm.apply_metadata(rating(5), false);
    env.settle();
    assert_eq!(writer.calls().len(), 1);
}

// ---- failures ---------------------------------------------------------------------------------------------------------------

#[test]
fn a_failed_write_restores_the_value_and_tells_the_user() {
    let mut rig = Rig::new();
    rig.rate(3);
    rig.env.settle();
    rig.writer.fail.store(true, Ordering::SeqCst);

    rig.rate(5);
    assert_eq!(rig.shown_stars("1.jpg"), Some(5));
    rig.env.settle();

    assert_eq!(rig.shown_stars("1.jpg"), Some(3));
    assert_eq!(rig.stars("1.xmp"), Some(3));
    assert_eq!(
        rig.env.vm.status_text(),
        "Rating of 1.jpg was not saved: scripted failure."
    );
    assert!(rig.env.vm.overlay_model().status_is_error);
    assert!(lock(&rig.env.dialog.errors).is_empty(), "no window is closing");
}

#[test]
fn a_lone_jpeg_is_refused_with_a_reason() {
    let mut rig = Rig::with(&["1.jpg"], no_raw());
    rig.env.format.use_language(true);
    rig.rate(5);
    rig.env.settle();

    assert!(!rig.exists("1.xmp"));
    assert_eq!(rig.shown_stars("1.jpg"), None);
    let reason = feature_texts::vietnamese(FeatureText::LoneJpeg);
    assert_eq!(
        rig.env.vm.status_text(),
        format!("Chưa lưu được số sao của 1.jpg: {reason}")
    );
}

#[test]
fn a_panicking_write_is_reported_and_the_queue_goes_on() {
    let mut rig = Rig::new();
    rig.writer.panic_once.store(true, Ordering::SeqCst);
    rig.rate_and_next(5);
    rig.settle_holding_writes();
    rig.rate(4);

    rig.env.settle();

    assert_eq!(rig.stars("1.xmp"), None);
    assert_eq!(rig.stars("2.xmp"), Some(4));
    assert_eq!(rig.shown_stars("1.jpg"), None);
    assert!(!rig.env.vm.defer_close_for_file_action(), "nothing left outstanding");
}

/// Runs jobs only when the test says so (the coordinator alone, so an older report can be applied after a newer key).
#[derive(Default)]
struct Jobs(Mutex<Vec<BackgroundJob>>);

impl BackgroundRunner for Jobs {
    fn run(&self, _name: &'static str, job: BackgroundJob) {
        lock(&self.0).push(job);
    }
}

#[test]
fn an_older_failure_neither_hides_a_newer_key_nor_reports_over_it() {
    struct Refuses;
    impl MetadataWriter for Refuses {
        fn write(
            &self,
            _photo: &str,
            _change: &XmpChange,
            _expected: Option<&XmpChange>,
        ) -> Result<Replaced, MetadataFailure> {
            Err(MetadataFailure::Refused(TargetRefusal::ReadOnlyFormat))
        }
    }
    let jobs = Arc::new(Jobs::default());
    let reports = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&reports);
    let mut coordinator = MetadataCoordinator::new(Arc::new(Refuses), jobs.clone(), move |event| {
        lock(&sink).push(event);
    });
    let run = || {
        let job = lock(&jobs.0).pop().expect("a drain job");
        job();
    };
    coordinator.submit(r"C:\p\a.cr3", rating(1));
    run();
    coordinator.submit(r"C:\p\a.cr3", rating(2));
    let older = lock(&reports).remove(0);

    assert!(coordinator.complete(older).is_none(), "a newer key is on its way");
    assert_eq!(coordinator.value(r"C:\p\a.cr3").rating, Rating::new(2));
    assert!(coordinator.is_busy());

    run();
    let newer = lock(&reports).remove(0);
    let not_saved = coordinator.complete(newer).expect("the last value was not saved");
    assert_eq!(not_saved.change, rating(2));
    assert_eq!(coordinator.value(r"C:\p\a.cr3").rating, None);
    assert!(!coordinator.is_busy());
}

// ---- file actions -----------------------------------------------------------------------------------------------------------

#[test]
fn a_move_waits_for_the_writes_of_its_photo() {
    let mut rig = Rig::new();
    rig.rate(5);
    rig.env.vm.run_action(0); // Move to Sorted
    rig.settle_holding_writes();

    assert_eq!(rig.env.runner.count_of("FileAction"), 0, "the move has not started");
    assert!(rig.exists("1.jpg"));
    assert!(rig.env.vm.is_file_action_in_progress());

    assert!(rig.env.runner.run_tagged(WRITE));
    rig.settle_holding_action();
    assert_eq!(rig.stars("1.xmp"), Some(5), "written before the move starts");
    assert_eq!(rig.env.runner.count_of("FileAction"), 1);

    rig.env.settle();
    assert!(!rig.exists("1.jpg"));
    assert!(!rig.env.vm.is_file_action_in_progress());
}

#[test]
fn a_waiting_action_is_not_run_on_another_photo() {
    let mut rig = Rig::new();
    rig.rate(5);
    rig.env.vm.run_action(0);
    rig.env.vm.next();
    rig.settle_holding_writes();
    assert_eq!(rig.current(), "2.jpg");

    rig.env.settle();

    assert!(rig.exists("1.jpg") && rig.exists("2.jpg"), "nothing was moved");
    assert!(!rig.env.vm.is_file_action_in_progress());
    assert_eq!(
        rig.env.vm.status_text(),
        feature_texts::english(FeatureText::ActionNotRun)
    );
    assert_eq!(rig.stars("1.xmp"), Some(5));
}

#[test]
fn an_action_on_another_photo_does_not_wait() {
    let mut rig = Rig::new();
    rig.rate_and_next(5);
    rig.env.vm.run_action(0);
    rig.settle_holding_writes();

    assert!(!rig.exists("2.jpg"), "moved while the write of 1.jpg is still waiting");
    rig.env.settle();
    assert_eq!(rig.stars("1.xmp"), Some(5));
}

#[test]
fn a_write_accepted_during_a_copy_of_its_photo_runs_after_it() {
    let mut rig = Rig::new();
    rig.env.vm.run_action(1); // Copy to Backup
    rig.settle_holding_action();
    rig.rate(4);

    assert_eq!(rig.env.runner.count_of(WRITE), 0, "held while the copy runs");
    assert_eq!(rig.shown_stars("1.jpg"), Some(4));

    rig.env.settle();
    assert_eq!(rig.stars("1.xmp"), Some(4));
}

#[test]
fn a_write_accepted_during_a_rename_follows_the_new_name() {
    let mut rig = Rig::with(&["1.jpg", "1.cr3"], grouped_pairs());
    rig.env.vm.rename_current("9");
    rig.settle_holding_action();
    rig.rate(4);

    rig.env.settle();

    assert!(rig.exists("9.jpg") && rig.exists("9.cr3"));
    assert_eq!(rig.stars("9.xmp"), Some(4));
    assert!(!rig.exists("1.xmp"));
    assert_eq!(rig.shown_stars("9.jpg"), Some(4));
}

#[test]
fn a_write_follows_a_rename_whose_folder_was_left() {
    let mut rig = Rig::with(&["1.jpg", "1.cr3"], grouped_pairs());
    let (other, _) = rig.env.images("other", &["x.jpg"]);
    rig.env.vm.rename_current("9");
    rig.settle_holding_action();
    rig.rate(4);
    rig.env.vm.open_folder(&other, None).unwrap();
    rig.settle_holding_action();

    rig.env.settle();

    assert_eq!(rig.stars("9.xmp"), Some(4));
}

#[test]
fn a_write_accepted_during_the_undo_of_a_rename_follows_the_restored_name() {
    let mut rig = Rig::with(&["1.jpg", "1.cr3"], grouped_pairs());
    rig.env.vm.rename_current("9");
    rig.env.settle();
    rig.env.vm.undo();
    rig.settle_holding_action();
    rig.rate(2);
    assert_eq!(rig.env.runner.count_of(WRITE), 0, "held while the undo runs");

    rig.env.settle();

    assert!(rig.exists("1.jpg"));
    assert_eq!(rig.stars("1.xmp"), Some(2));
}

#[test]
fn undo_waits_for_the_writes() {
    let mut rig = Rig::new();
    rig.env.vm.run_action(0);
    rig.env.settle();
    rig.rate(5); // 2.jpg
    rig.env.vm.undo();
    rig.settle_holding_writes();

    assert!(!rig.exists("1.jpg"), "the undo has not started");
    assert!(rig.env.vm.is_file_action_in_progress());

    rig.env.settle();
    assert!(!rig.exists("1.jpg"), "the rating is newer than the move");
    assert_eq!(rig.stars("2.xmp"), Some(0), "written, then undone");
    assert!(!rig.env.vm.is_file_action_in_progress());
}

#[test]
fn duplicate_cleanup_waits_for_the_writes_and_holds_later_ones() {
    let mut rig = Rig::new();
    rig.rate(5);
    rig.env.vm.remove_duplicates(false);
    rig.settle_holding_writes();
    assert_eq!(rig.env.runner.count_of("Hashing"), 0, "not started yet");
    assert!(rig.env.vm.is_file_action_in_progress());

    assert!(rig.env.runner.run_tagged(WRITE));
    rig.env.pump();
    assert_eq!(rig.env.runner.count_of("Hashing"), 1);
    rig.rate(1);
    assert_eq!(rig.env.runner.count_of(WRITE), 0, "held while the cleanup runs");

    rig.env.settle();
    assert!(!rig.env.vm.is_file_action_in_progress());
    assert_eq!(rig.writer.calls().len(), 2);
}

#[test]
fn a_close_waits_for_the_writes() {
    let mut rig = Rig::new();
    let (ran, waiter) = flag_waiter();
    assert!(!rig.env.vm.defer_close_for_file_action());
    rig.rate(5);

    assert!(rig.env.vm.defer_close_for_file_action(), "a write is outstanding");
    assert!(!rig.env.vm.is_idle());
    assert!(!rig.env.vm.when_file_action_idle(waiter));
    rig.settle_holding_writes();
    assert!(!ran.load(Ordering::SeqCst));

    rig.env.settle();
    assert!(ran.load(Ordering::SeqCst));
    assert!(!rig.env.vm.defer_close_for_file_action());
    assert_eq!(rig.stars("1.xmp"), Some(5));

    let (ran, waiter) = flag_waiter();
    assert!(rig.env.vm.when_file_action_idle(waiter), "runs at once when idle");
    assert!(ran.load(Ordering::SeqCst));
}

// ---- keys while the Explorer order is pending --------------------------------------------------------------------------------

/// Four such photos, opened at `1.jpg` with the Explorer query held back: navigation waits for the order.
fn pending_order() -> Rig {
    let mut env = MainEnv::with_options(no_raw());
    let writer = Recorder::new(env.root.join("xmp-backup"));
    env.vm.set_metadata_writer(writer.clone(), true);
    let (folder, files) = env.images("album", &["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);
    for raw in ["1.cr3", "2.cr3", "3.cr3", "4.cr3"] {
        env.add_image(&folder, raw);
    }
    env.explorer.set_order(files.clone());
    env.vm.open_folder(&folder, Some(&files[0])).unwrap();
    env.settle_holding("the opened file to be presented", &["Explorer"], |_| false);
    assert_eq!(env.runner.count_of("Explorer"), 1);
    Rig { env, writer, folder }
}

#[test]
fn two_rate_and_next_keys_during_a_pending_order_rate_two_photos() {
    let mut rig = pending_order();
    rig.rate_and_next(5);
    rig.rate_and_next(3);

    rig.env.settle();

    assert_eq!(rig.stars("1.xmp"), Some(5));
    assert_eq!(rig.stars("2.xmp"), Some(3));
    assert_eq!(rig.current(), "3.jpg");
}

#[test]
fn a_rating_after_a_queued_navigation_rates_the_photo_it_leads_to() {
    let mut rig = pending_order();
    rig.env.vm.next();
    rig.rate(5);

    rig.env.settle();

    assert_eq!(rig.stars("1.xmp"), None);
    assert_eq!(rig.stars("2.xmp"), Some(5));
}

#[test]
fn a_close_waits_for_a_rating_that_waits_for_the_navigation() {
    let mut rig = pending_order();
    let (ran, waiter) = flag_waiter();
    rig.rate(1); // written while the other key still waits
    rig.env.vm.next();
    rig.rate(5);

    assert!(
        rig.env.vm.defer_close_for_file_action(),
        "a rating is still to be applied"
    );
    assert!(!rig.env.vm.when_file_action_idle(waiter));
    rig.env.settle_holding("nothing new", &["Explorer"], |_| false);
    assert!(!ran.load(Ordering::SeqCst));

    rig.env.settle();
    assert!(ran.load(Ordering::SeqCst));
    assert_eq!(rig.stars("2.xmp"), Some(5));
}

#[test]
fn a_waiting_close_goes_on_when_the_parked_rating_finds_no_photo() {
    let mut rig = pending_order();
    let (ran, waiter) = flag_waiter();
    rig.env.vm.next();
    rig.rate(5);
    assert!(!rig.env.vm.when_file_action_idle(waiter));
    rig.env
        .vm
        .catalog_mut_for_tests()
        .reset(Vec::new(), RawPairMode::Separate, None);

    rig.env.settle();

    assert!(ran.load(Ordering::SeqCst));
    assert!(rig.writer.calls().is_empty());
}

// ---- what waits for writes, and a folder change or a close meanwhile ----------------------------------------------------------

#[test]
fn a_waiting_duplicate_cleanup_does_not_run_on_another_folder() {
    let mut rig = Rig::new();
    let (other, _) = rig.env.images("other", &["x.jpg", "y.jpg"]);
    rig.rate(5);
    rig.env.vm.remove_duplicates(false);
    rig.env.vm.open_folder(&other, None).unwrap();
    rig.settle_holding_writes();

    rig.env.settle();

    assert!(
        lock(&rig.env.dialog.batch_reviews).is_empty(),
        "nothing offered for deletion"
    );
    assert!(Path::new(&other).join("x.jpg").exists() && Path::new(&other).join("y.jpg").exists());
    assert!(!rig.env.vm.is_file_action_in_progress());
    assert_eq!(
        rig.env.vm.status_text(),
        rig.env.text("status.duplicateCheckCanceledFolderChanged")
    );
    assert_eq!(rig.stars("1.xmp"), Some(5));
}

#[test]
fn escape_cancels_a_duplicate_cleanup_that_waits_for_writes() {
    let mut rig = Rig::new();
    rig.rate(5);
    rig.env.vm.remove_duplicates(false);
    rig.settle_holding_writes();

    assert!(rig.env.vm.cancel_duplicate_check(), "Esc is consumed");
    assert!(!rig.env.vm.cancel_duplicate_check(), "the next Esc is not");
    rig.env.settle();

    assert!(lock(&rig.env.dialog.batch_reviews).is_empty());
    assert!(!rig.env.vm.is_file_action_in_progress());
    assert_eq!(rig.env.vm.status_text(), rig.env.text("status.duplicateCheckCanceled"));
    assert_eq!(rig.stars("1.xmp"), Some(5));
}

#[test]
fn a_close_cancels_a_duplicate_cleanup_that_waits_for_writes() {
    let mut rig = Rig::new();
    let (ran, waiter) = flag_waiter();
    rig.rate(5);
    rig.env.vm.remove_duplicates(false);

    assert!(rig.env.vm.defer_close_for_file_action());
    assert!(!rig.env.vm.when_file_action_idle(waiter));
    rig.env.settle();

    assert!(ran.load(Ordering::SeqCst));
    assert!(lock(&rig.env.dialog.batch_reviews).is_empty());
    assert!(rig.exists("2.jpg") && rig.exists("3.jpg"));
}

#[test]
fn an_undo_that_waited_does_not_replace_a_folder_opened_meanwhile() {
    let mut rig = Rig::new();
    let (other, _) = rig.env.images("other", &["x.jpg"]);
    rig.env.vm.run_action(0);
    rig.env.settle();
    rig.rate(0); // Changes nothing, so the Undo still takes the move.
    rig.env.vm.undo();
    rig.env.vm.open_folder(&other, None).unwrap();
    rig.settle_holding_writes();

    rig.env.settle();

    assert!(rig.exists("1.jpg"), "the file is restored either way");
    assert_eq!(rig.env.vm.shown_folder(), Some(other.as_str()));
    assert_eq!(rig.current(), "x.jpg");
    assert!(!rig.env.vm.is_file_action_in_progress());
}

#[test]
fn a_write_that_fails_while_the_window_closes_is_shown_before_it_closes() {
    let mut rig = Rig::new();
    rig.writer.fail.store(true, Ordering::SeqCst);
    rig.rate_and_next(5);
    rig.rate(3);
    assert!(rig.env.vm.defer_close_for_file_action());
    let dialog = Arc::clone(&rig.env.dialog);
    let shown_at_close = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&shown_at_close);
    rig.env
        .vm
        .when_file_action_idle(Box::new(move || *lock(&seen) = Some(lock(&dialog.errors).clone())));

    rig.env.settle();

    let shown = lock(&shown_at_close).clone().expect("the close went on");
    assert_eq!(
        shown,
        vec![(
            feature_texts::english(FeatureText::NotSavedTitle),
            "Rating of 1.jpg was not saved: scripted failure.\nRating of 2.jpg was not saved: scripted failure."
                .to_owned()
        )]
    );
}

// ---- undo moves the target of a waiting write ---------------------------------------------------------------------------------

#[test]
fn a_write_follows_the_undo_of_a_rename_whose_folder_was_left() {
    let mut rig = Rig::with(&["1.jpg", "1.cr3"], grouped_pairs());
    let (other, _) = rig.env.images("other", &["x.jpg"]);
    rig.env.vm.rename_current("9");
    rig.env.settle();
    rig.env.vm.undo();
    rig.settle_holding_action();
    rig.rate(2);
    rig.env.vm.open_folder(&other, None).unwrap();
    rig.settle_holding_action();

    rig.env.settle();

    assert_eq!(rig.stars("1.xmp"), Some(2));
    assert!(!rig.exists("9.xmp"));
}

#[test]
fn a_write_follows_the_undo_of_a_move_seen_from_the_destination() {
    let mut rig = Rig::with(&["1.jpg", "1.cr3", "2.jpg", "2.cr3"], grouped_pairs());
    rig.env.vm.run_action(0);
    rig.env.settle();
    let sorted = rig.path("Sorted");
    rig.env.open(&sorted);
    assert_eq!(rig.current(), "1.jpg");
    rig.env.vm.undo();
    rig.settle_holding_action();
    rig.rate(3);

    rig.env.settle();

    assert_eq!(rig.stars("1.xmp"), Some(3));
    assert!(!rig.exists("Sorted/1.xmp"));
}

// ---- what is remembered after a rename -----------------------------------------------------------------------------------------

#[test]
fn saved_values_stay_with_the_raw_when_its_jpeg_is_renamed_alone() {
    let mut rig = Rig::with(&["1.jpg", "1.cr3"], no_raw());
    rig.rate(5);
    rig.env.settle();

    rig.env.vm.rename_current("9");
    rig.env.settle();

    assert!(rig.exists("9.jpg") && rig.exists("1.cr3") && rig.exists("1.xmp"));
    assert_eq!(rig.shown_stars("9.jpg"), None);
    assert_eq!(rig.shown_stars("1.cr3"), Some(5));
}

#[test]
fn saved_values_follow_a_renamed_pair() {
    let mut rig = Rig::with(&["1.jpg", "1.cr3"], grouped_pairs());
    rig.rate(5);
    rig.env.settle();

    rig.env.vm.rename_current("9");
    rig.env.settle();

    assert_eq!(rig.shown_stars("9.jpg"), Some(5));
    assert_eq!(rig.shown_stars("1.jpg"), None);
}

// ---- keys while a move runs ---------------------------------------------------------------------------------------------------

#[test]
fn a_key_during_a_move_rates_the_photo_shown_next_and_not_the_moved_one() {
    let mut rig = Rig::new();
    rig.env.vm.run_action(0);
    rig.settle_holding_action();
    assert_eq!(rig.current(), "2.jpg");
    rig.rate(4);

    rig.env.settle();

    assert!(!rig.exists("1.jpg"));
    assert_eq!(rig.stars("2.xmp"), Some(4));
    assert_eq!(rig.stars("1.xmp"), None);
    assert_eq!(rig.stars("Sorted/1.xmp"), None);
}

#[test]
fn a_key_on_a_photo_with_the_base_name_of_the_moved_one_waits_for_the_move() {
    let separate = EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::Separate;
        }),
        ..EnvOptions::default()
    };
    let mut rig = Rig::with(&["1.jpg", "1.raf"], separate);
    assert_eq!(rig.current(), "1.jpg");
    rig.env.vm.run_action(0);
    rig.settle_holding_action();
    assert_eq!(rig.current(), "1.raf");
    rig.rate(4);
    assert_eq!(rig.env.runner.count_of(WRITE), 0, "held while the move runs");

    rig.env.settle();

    assert!(!rig.exists("1.jpg") && rig.exists("1.raf"));
    assert_eq!(rig.stars("1.xmp"), Some(4));
}

// ---- a queued file action that waits for writes holds the keys behind it -----------------------------------------------------

/// `Right, 5, Move` while the order is pending, then `after`.
fn queued_rate_and_move(after: impl FnOnce(&mut Rig)) -> Rig {
    let mut rig = pending_order();
    rig.env.vm.next();
    rig.rate(5);
    rig.env.vm.run_action(0); // Move to Sorted
    after(&mut rig);
    rig
}

#[test]
fn a_navigation_queued_behind_a_waiting_move_runs_after_it() {
    let mut rig = queued_rate_and_move(|rig| {
        rig.env.vm.next();
    });

    rig.env.settle();

    assert!(!rig.exists("2.jpg") && rig.exists("Sorted/2.jpg"), "B was moved");
    assert_eq!(rig.stars("2.xmp"), Some(5));
    assert_eq!(
        rig.current(),
        "4.jpg",
        "Right went on from the photo after the moved one"
    );
}

#[test]
fn a_rating_queued_behind_a_waiting_move_rates_the_photo_after_it() {
    let mut rig = queued_rate_and_move(|rig| rig.rate(3));

    rig.env.settle();

    assert!(rig.exists("Sorted/2.jpg"));
    assert_eq!(rig.stars("2.xmp"), Some(5));
    assert_eq!(rig.stars("3.xmp"), Some(3));
}

#[test]
fn a_key_pressed_while_the_queued_move_waits_lines_up_behind_it() {
    let mut rig = queued_rate_and_move(|rig| {
        rig.env.vm.next();
    });
    rig.settle_holding_writes();
    assert_eq!(rig.current(), "2.jpg", "nothing ran past the waiting move");
    rig.rate(3);

    rig.env.settle();

    assert_eq!(rig.stars("2.xmp"), Some(5));
    assert_eq!(rig.stars("4.xmp"), Some(3));
}

#[test]
fn a_close_waits_for_the_keys_behind_a_waiting_move() {
    let mut rig = queued_rate_and_move(|rig| rig.rate(3));
    let (ran, waiter) = flag_waiter();
    rig.settle_holding_writes();

    assert!(rig.env.vm.defer_close_for_file_action());
    assert!(!rig.env.vm.when_file_action_idle(waiter));
    rig.env.settle();

    assert!(ran.load(Ordering::SeqCst));
    assert!(rig.exists("Sorted/2.jpg"));
    assert_eq!(rig.stars("3.xmp"), Some(3));
}

#[test]
fn a_folder_change_drops_the_keys_behind_a_waiting_move() {
    let mut rig = queued_rate_and_move(|rig| rig.rate(3));
    let (other, _) = rig.env.images("other", &["x.jpg"]);
    rig.env.add_image(&other, "x.cr3");
    rig.settle_holding_writes();

    rig.env.vm.open_folder(&other, None).unwrap();
    rig.env.settle();

    assert!(rig.exists("2.jpg"), "the move was for the folder that was left");
    assert_eq!(rig.stars("2.xmp"), Some(5));
    assert_eq!(rig.current(), "x.jpg");
    assert!(!Path::new(&other).join("x.xmp").exists());
}

#[test]
fn a_waiting_move_that_is_not_run_drops_the_keys_behind_it() {
    let mut rig = queued_rate_and_move(|rig| rig.rate(3));
    rig.settle_holding_writes();
    rig.env.vm.catalog_mut_for_tests().set_current(3);

    rig.env.settle();

    assert!(rig.exists("2.jpg"), "nothing was moved");
    assert_eq!(rig.stars("4.xmp"), None);
    assert_eq!(
        rig.env.vm.status_text(),
        feature_texts::english(FeatureText::ActionNotRun)
    );
}

// ---- keys held behind a file action fail closed --------------------------------------------------------------------------------

fn not_run() -> String {
    feature_texts::english(FeatureText::ActionNotRun)
}

/// `Right, 5, <action>, after` while the order is pending, then everything runs.
fn rate_then_action(setup: impl FnOnce(&mut Rig), action: impl FnOnce(&mut Rig)) -> Rig {
    let mut rig = pending_order();
    setup(&mut rig);
    rig.env.vm.next();
    rig.rate(5);
    action(&mut rig);
    rig.env.settle();
    rig
}

/// The action did not run, so `3` must not rate the photo it was about to remove.
fn assert_held_rating_dropped(rig: &Rig) {
    assert!(rig.exists("2.jpg"), "the photo is still there");
    assert_eq!(rig.stars("2.xmp"), Some(5), "the held 3 was dropped");
    assert_eq!(rig.stars("3.xmp"), None);
    assert_eq!(rig.env.vm.status_text(), not_run());
}

fn refuse_confirmation(rig: &mut Rig) {
    rig.env
        .update_settings(|settings| settings.confirm_before_delete = true);
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
}

#[test]
fn a_declined_delete_drops_the_keys_behind_it() {
    let rig = rate_then_action(refuse_confirmation, |rig| {
        rig.env.vm.recycle();
        rig.rate(3);
    });

    assert_eq!(rig.env.dialog.confirmations.lock().unwrap().len(), 1);
    assert_held_rating_dropped(&rig);
}

#[test]
fn a_delete_refused_without_a_recycle_bin_drops_the_keys_behind_it() {
    let rig = rate_then_action(
        |rig| rig.env.bin.no_bin_for(&rig.path("2.jpg")),
        |rig| {
            rig.env.vm.recycle();
            rig.rate(3);
        },
    );

    assert_eq!(rig.env.dialog.errors.lock().unwrap().len(), 1);
    assert_held_rating_dropped(&rig);
}

#[test]
fn a_cancelled_folder_picker_drops_the_keys_behind_the_move() {
    let rig = rate_then_action(
        |_| {},
        |rig| {
            rig.env.vm.move_to_folder(true);
            rig.rate(3);
        },
    );

    assert_eq!(rig.env.picker.calls.lock().unwrap().len(), 1);
    assert_held_rating_dropped(&rig);
}

/// Without a rating before it, the delete does not wait for a write: it is declined inside the parked-key loop.
#[test]
fn a_delete_declined_without_waiting_drops_the_keys_behind_it() {
    let mut rig = pending_order();
    refuse_confirmation(&mut rig);
    rig.env.vm.next();
    rig.env.vm.recycle();
    rig.rate(3);

    rig.env.settle();

    assert!(rig.writer.calls().is_empty());
    assert_eq!(rig.env.vm.status_text(), not_run());
}

#[test]
fn a_held_rating_does_not_run_before_a_queued_delete() {
    let rig = rate_then_action(
        |_| {},
        |rig| {
            rig.env.vm.run_action(0); // Move to Sorted
            rig.env.vm.recycle();
            rig.rate(3);
        },
    );

    assert!(rig.exists("Sorted/2.jpg"));
    assert!(!rig.exists("3.jpg"), "the delete ran on the photo after the moved one");
    assert_eq!(rig.stars("3.xmp"), None, "the held 3 was dropped");
    assert_eq!(rig.env.vm.status_text(), not_run());
}

#[test]
fn a_held_navigation_does_not_overtake_a_queued_delete() {
    let rig = rate_then_action(
        |_| {},
        |rig| {
            rig.env.vm.run_action(0);
            rig.env.vm.recycle();
            rig.env.vm.next();
        },
    );

    assert!(!rig.exists("3.jpg"), "the delete took the photo it was pressed on");
    assert!(rig.exists("4.jpg"));
}

/// The rating was pressed before the delete, so it is certain which photo it is for.
#[test]
fn a_rating_held_before_a_queued_delete_still_runs() {
    let rig = rate_then_action(
        |_| {},
        |rig| {
            rig.env.vm.run_action(0);
            rig.rate(3);
            rig.env.vm.recycle();
        },
    );

    assert!(rig.exists("Sorted/2.jpg"));
    assert_eq!(rig.stars("3.xmp"), Some(3));
    assert!(!rig.exists("3.jpg"));
}

#[test]
fn a_delete_left_behind_by_a_folder_change_drops_the_keys_behind_it() {
    let mut rig = pending_order();
    let (other, _) = rig.env.images("other", &["x.jpg"]);
    rig.env.add_image(&other, "x.cr3");
    rig.env.vm.next();
    rig.env.vm.recycle();
    rig.rate(3);
    rig.env.vm.open_folder(&other, None).unwrap();

    rig.env.settle();

    assert_eq!(rig.current(), "x.jpg");
    assert!(rig.exists("2.jpg"));
    assert!(rig.writer.calls().is_empty());
}

// ---- a command reaches only the photo it was meant for -----------------------------------------------------------------------

fn advance_held() -> String {
    feature_texts::english(FeatureText::AdvanceHeld)
}

#[test]
fn shift_rating_stays_while_a_move_is_queued_behind_a_copy() {
    let mut rig = Rig::new();
    rig.env.vm.run_action(1); // Copy to Backup
    rig.settle_holding_action();
    rig.env.vm.run_action(0); // Move to Sorted, queued

    rig.rate_and_next(3);

    assert_eq!(rig.current(), "1.jpg");
    assert_eq!(rig.env.vm.status_text(), advance_held());
    rig.env.settle();
    assert!(
        !rig.exists("1.jpg") && rig.exists("2.jpg"),
        "the move took its own photo"
    );
    assert_eq!(rig.writer.calls(), vec![("1.jpg".to_owned(), rating(3))]);
}

#[test]
fn shift_rating_stays_while_a_move_waits_for_writes() {
    let mut rig = Rig::new();
    rig.rate(5);
    rig.env.vm.run_action(0); // Move to Sorted

    rig.rate_and_next(3);

    assert_eq!(rig.current(), "1.jpg");
    assert_eq!(rig.env.vm.status_text(), advance_held());
    rig.env.settle();
    assert!(
        !rig.exists("1.jpg") && rig.exists("2.jpg"),
        "the move took its own photo"
    );
    assert_eq!(rig.stars("1.xmp"), Some(3), "the sidecar stays with the RAW");
    assert_eq!(rig.stars("2.xmp"), None);
}

#[test]
fn shift_rating_moves_on_while_only_a_running_command_holds_its_own_path() {
    let mut rig = Rig::new();
    rig.env.vm.run_action(1); // Copy to Backup
    rig.settle_holding_action();

    rig.rate_and_next(3);

    assert_eq!(rig.current(), "2.jpg");
    assert_ne!(rig.env.vm.status_text(), advance_held());
}

#[test]
fn shift_rating_moves_on_past_a_command_of_a_folder_that_was_left() {
    let mut rig = Rig::new();
    let (other, _) = rig.env.images("other", &["x.jpg", "y.jpg"]);
    rig.env.vm.run_action(1); // Copy to Backup
    rig.settle_holding_action();
    rig.env.vm.run_action(0); // queued for the folder that is left
    rig.env.vm.open_folder(&other, None).unwrap();
    rig.settle_holding_action();
    assert_eq!(rig.current(), "x.jpg");

    rig.rate_and_next(3);

    assert_eq!(rig.current(), "y.jpg");
}

/// F2 on the photo on screen, `name` typed, OK.
fn rename_by_prompt(rig: &mut Rig, name: &str) {
    let source = rig.env.vm.catalog().current().unwrap().path().to_owned();
    rig.env.vm.prompt_rename_current();
    assert!(rig.env.vm.take_rename_prompt().is_some());
    rig.env.vm.finish_rename_prompt(&source, Some(name));
}

#[test]
fn a_queued_prompt_rename_is_refused_after_the_selection_moved() {
    let mut rig = Rig::new();
    rig.env.vm.run_action(1); // Copy to Backup
    rig.settle_holding_action();
    rename_by_prompt(&mut rig, "9");
    rig.env.vm.next();

    rig.env.settle();

    assert!(rig.exists("1.jpg") && rig.exists("2.jpg") && !rig.exists("9.jpg"));
    assert_eq!(rig.env.vm.status_text(), not_run());
    assert!(!rig.env.vm.is_file_action_in_progress());
}

#[test]
fn a_queued_prompt_rename_runs_on_the_photo_it_was_typed_for() {
    let mut rig = Rig::new();
    rig.env.vm.run_action(1); // Copy to Backup
    rig.settle_holding_action();
    rename_by_prompt(&mut rig, "9");

    rig.env.settle();

    assert!(rig.exists("9.jpg") && !rig.exists("1.jpg"));
}

#[test]
fn a_second_queued_prompt_rename_follows_the_photo_the_first_one_renamed() {
    let mut rig = Rig::new();
    rig.env.vm.run_action(1); // Copy to Backup
    rig.settle_holding_action();
    rename_by_prompt(&mut rig, "9");
    rename_by_prompt(&mut rig, "8"); // Still shown as 1.jpg.

    rig.env.settle();

    assert!(rig.exists("8.jpg") && !rig.exists("9.jpg") && !rig.exists("1.jpg"));
    assert_ne!(rig.env.vm.status_text(), not_run());
    assert!(!rig.env.vm.is_file_action_in_progress());
}

#[test]
fn a_prompt_rename_behind_a_held_navigation_is_refused_and_drops_the_keys_behind_it() {
    let mut rig = pending_order();
    rig.env.vm.next();
    rename_by_prompt(&mut rig, "9");
    rig.rate(3);

    rig.env.settle();

    assert!(rig.exists("1.jpg") && rig.exists("2.jpg") && !rig.exists("9.jpg"));
    assert!(rig.writer.calls().is_empty());
    assert_eq!(rig.env.vm.status_text(), not_run());
}

/// A second folder, `x.jpg` and `y.jpg`, each with a same-name RAW.
fn other_pairs(rig: &Rig) -> (String, Vec<String>) {
    let (other, files) = rig.env.images("other", &["x.jpg", "y.jpg"]);
    rig.env.add_image(&other, "x.cr3");
    rig.env.add_image(&other, "y.cr3");
    (other, files)
}

#[test]
fn a_move_of_a_left_folder_keeps_the_keys_of_the_new_one() {
    let mut rig = Rig::new();
    let (other, files) = other_pairs(&rig);
    rig.rate(5);
    rig.env.vm.run_action(0); // waits for the write
    rig.settle_holding_writes();
    rig.env.explorer.set_order(files.clone());
    rig.env.vm.open_folder(&other, Some(&files[0])).unwrap();
    rig.env
        .settle_holding("the opened file to be presented", &["Explorer", WRITE], |_| false);
    rig.env.vm.next();
    rig.rate(3);

    // The write ends while the new folder still waits for its order.
    rig.env
        .settle_holding("the write to be reported", &["Explorer"], |_| false);
    assert_ne!(rig.env.vm.status_text(), not_run());
    rig.env.settle();

    assert!(rig.exists("1.jpg"), "the move was for the folder that was left");
    assert_eq!(rig.current(), "y.jpg");
    assert!(
        Path::new(&other).join("y.xmp").exists(),
        "the held key rated the photo of the new folder"
    );
}

#[test]
fn a_parked_command_of_a_left_folder_drops_the_held_keys_but_not_a_later_one() {
    let mut rig = pending_order();
    let (other, files) = other_pairs(&rig);
    rig.env.vm.next();
    rig.env.vm.recycle();
    rig.rate(3);
    rig.env.explorer.set_order(files.clone());
    // The new load releases the old order gate: the held keys run now, on the folder still on screen.
    rig.env.vm.open_folder(&other, Some(&files[0])).unwrap();
    assert_eq!(rig.current(), "2.jpg", "the new folder is not shown yet");
    assert_eq!(rig.env.vm.status_text(), not_run());
    rig.rate(4);

    rig.env.settle();

    assert!(rig.exists("2.jpg"), "the delete was for the folder that was left");
    assert_eq!(
        rig.writer.calls(),
        vec![("2.jpg".to_owned(), rating(4))],
        "the held key was dropped, the later one is for the photo on screen at its press"
    );
    assert_eq!(rig.current(), "x.jpg", "no held key moved the new folder");
}

// ---- R5b: the sidecar of the photo on screen, the badge and the switch ----------------------------------------------------

/// A minimal XMP sidecar as Lightroom would leave it.
fn write_sidecar(rig: &Rig, name: &str, stars: u8) {
    let text = format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
         <rdf:Description rdf:about=\"\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmp:Rating=\"{stars}\"/>\
         </rdf:RDF></x:xmpmeta>"
    );
    std::fs::write(rig.path(name), text).unwrap();
}

/// A writer that also reads (the production reader), over the recording writer.
struct Reading(Arc<Recorder>);

impl MetadataWriter for Reading {
    fn write(
        &self,
        photo: &str,
        change: &XmpChange,
        expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        self.0.write(photo, change, expected)
    }

    fn read(&self, photo: &str) -> Option<XmpMetadata> {
        self.0.real.read(photo)
    }
}

/// `Rig::new` with sidecars on disk before the folder is opened.
fn reading_rig(sidecars: &[(&str, u8)], enabled: bool) -> Rig {
    let mut env = MainEnv::with_options(no_raw());
    let writer = Recorder::new(env.root.join("xmp-backup"));
    env.vm.set_metadata_writer(Arc::new(Reading(writer.clone())), enabled);
    let (folder, _) = env.images("album", &["1.jpg", "1.cr3", "2.jpg", "2.cr3"]);
    let mut rig = Rig { env, writer, folder };
    for (name, stars) in sidecars {
        write_sidecar(&rig, name, *stars);
    }
    let folder = rig.folder.clone();
    rig.env.open(&folder);
    rig
}

#[test]
fn the_badge_shows_the_rating_the_sidecar_of_the_photo_on_screen_already_has() {
    let mut rig = reading_rig(&[("1.xmp", 4), ("2.xmp", 2)], true);
    assert_eq!(rig.shown_stars("1.jpg"), Some(4));
    assert_eq!(rig.env.vm.overlay_model().metadata_badge_text, "★★★★");
    assert_eq!(rig.shown_stars("2.jpg"), None, "only the photo on screen is read");

    let changes = rig.env.vm.next();
    assert!(!changes.is_empty());
    rig.env.settle();

    assert_eq!(rig.env.vm.overlay_model().metadata_badge_text, "★★");
    assert!(rig.writer.calls().is_empty(), "reading writes nothing");
}

#[test]
fn a_read_never_replaces_a_value_that_still_waits_to_be_written() {
    let mut rig = reading_rig(&[("1.xmp", 4)], false);
    // Switched on and rated before the read has run.
    rig.env.vm.set_rating_enabled(true);
    rig.rate(1);
    assert_eq!(rig.shown_stars("1.jpg"), Some(1));

    rig.env.settle();

    assert_eq!(rig.shown_stars("1.jpg"), Some(1));
    assert_eq!(rig.stars("1.xmp"), Some(1));
}

#[test]
fn a_reopened_folder_reads_the_sidecar_again() {
    let mut rig = reading_rig(&[("1.xmp", 4)], true);
    write_sidecar(&rig, "1.xmp", 5);
    let folder = rig.folder.clone();
    rig.env.open(&folder);
    assert_eq!(rig.shown_stars("1.jpg"), Some(5));
}

#[test]
fn with_rating_off_there_is_no_badge_and_no_sidecar_is_read() {
    let mut rig = reading_rig(&[("1.xmp", 4)], false);
    assert_eq!(rig.shown_stars("1.jpg"), None);
    assert_eq!(rig.env.vm.overlay_model().metadata_badge_text, "");
    assert!(rig.env.vm.rating_menu_state().is_none());

    let on = rig.env.vm.set_rating_enabled(true);
    assert!(on.metadata);
    rig.env.settle();
    assert_eq!(rig.env.vm.overlay_model().metadata_badge_text, "★★★★");

    rig.env.vm.set_rating_enabled(false);
    assert_eq!(rig.env.vm.overlay_model().metadata_badge_text, "");
}

/// The production switch and writer over files of the test root.
fn settings_writer(rig: &MainEnv) -> Arc<SettingsMetadataWriter> {
    Arc::new(SettingsMetadataWriter::new(
        Arc::new(PhysicalFileSystem),
        Arc::new(RenameReplacer),
        Arc::new(SystemClock),
        rig.root.join("data").join("metadata-settings.json"),
        rig.root.join("data").join("xmp-backup"),
    ))
}

#[test]
fn the_switch_is_loaded_and_saved_by_worker_jobs() {
    let mut env = MainEnv::with_options(no_raw());
    let store = settings_writer(&env);
    store.save_enabled(true).unwrap();
    env.vm.set_metadata_writer(store.clone(), false);

    env.vm.set_rating_store(store.clone());
    assert!(!env.vm.rating_enabled(), "not read on the UI thread");
    env.settle();
    assert!(env.vm.rating_enabled());

    let changes = env.vm.toggle_rating();
    assert!(changes.metadata && !env.vm.rating_enabled(), "shows at once");
    assert!(store.load_enabled(), "not written on the UI thread");
    assert!(env.vm.defer_close_for_file_action(), "a close waits for the save");
    env.settle();
    assert!(!store.load_enabled());
    assert_eq!(env.vm.rating_switch_state(), Some((false, "en".to_owned())));
}

#[test]
fn a_switch_made_before_the_load_is_back_wins_and_a_file_left_alone_is_reported() {
    let mut env = MainEnv::with_options(no_raw());
    let file = env.root.join("data").join("metadata-settings.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, r#"{"version":99,"ratingEnabled":false}"#).unwrap();
    let store = settings_writer(&env);
    env.vm.set_metadata_writer(store.clone(), false);
    env.vm.set_rating_store(store);

    env.vm.toggle_rating();
    env.settle();

    assert!(
        !env.vm.rating_enabled(),
        "a switch on that is not on disk does not stay"
    );
    assert!(env.vm.status_text().starts_with("The rating switch was not saved ("));
    assert!(std::fs::read_to_string(&file).unwrap().contains("99"));
}

// ---- R5b review: a close, a settings file that cannot be trusted, a stale badge, the menu target ---------------------------

#[test]
fn a_failed_write_is_shown_when_the_switch_save_is_what_lets_the_close_go_on() {
    let mut rig = Rig::new();
    let store = settings_writer(&rig.env);
    rig.env.vm.set_rating_store(store);
    rig.env.settle();
    rig.env.vm.set_rating_enabled(true);
    rig.writer.fail.store(true, Ordering::SeqCst);
    rig.rate(5);
    rig.env.vm.toggle_rating();
    assert!(rig.env.vm.defer_close_for_file_action());
    let shown_at_close = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&shown_at_close);
    let dialog = Arc::clone(&rig.env.dialog);
    rig.env
        .vm
        .when_file_action_idle(Box::new(move || *lock(&seen) = Some(lock(&dialog.errors).len())));

    // The write fails first, the save of the switch ends last.
    rig.env
        .settle_holding("everything but the switch save", &["rating-switch"], |_| false);
    assert_eq!(*lock(&shown_at_close), None);
    rig.env.settle();

    assert_eq!(*lock(&shown_at_close), Some(1), "the dialog comes before the close");
}

/// The production writer on a settings file of the test root that holds `content`; rating is on in the window.
fn settings_rig(content: &str) -> (Rig, PathBuf, Arc<SettingsMetadataWriter>) {
    let mut rig = Rig::new();
    let file = rig.env.root.join("data").join("metadata-settings.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, content).unwrap();
    let store = settings_writer(&rig.env);
    rig.env.vm.set_metadata_writer(store.clone(), true);
    (rig, file, store)
}

const ON: &str = r#"{"version":1,"ratingEnabled":true}"#;

#[test]
fn a_settings_file_that_cannot_be_understood_writes_no_sidecar() {
    for content in ["{ damaged", r#"{"version":99,"ratingEnabled":true}"#] {
        let (mut rig, file, _) = settings_rig(content);

        rig.rate(5);
        rig.env.settle();

        assert!(!rig.exists("1.xmp"), "{content}");
        assert_eq!(rig.shown_stars("1.jpg"), None);
        assert!(rig.env.vm.status_text().starts_with("Rating of 1.jpg was not saved: "));
        assert_eq!(std::fs::read_to_string(file).unwrap(), content);
    }
}

#[test]
fn a_window_does_not_write_after_another_one_switched_rating_off() {
    let (mut rig, _, _) = settings_rig(ON);
    rig.rate(2);
    rig.env.settle();
    assert_eq!(rig.stars("1.xmp"), Some(2));

    settings_writer(&rig.env).save_enabled(false).unwrap();
    rig.rate(5);
    rig.env.settle();

    assert_eq!(rig.stars("1.xmp"), Some(2));
    assert!(rig.env.vm.status_text().starts_with("Rating of 1.jpg was not saved: "));
    assert!(!rig.env.vm.rating_enabled(), "the window follows the file");
}

#[test]
fn keys_around_an_own_switch_are_written_before_the_save_is_back() {
    let (mut rig, _, store) = settings_rig(r#"{"version":1,"ratingEnabled":false}"#);
    rig.env.vm.set_metadata_writer(store.clone(), false);
    rig.env.vm.set_rating_store(store);
    rig.env.settle();

    rig.env.vm.toggle_rating();
    rig.rate(4);
    rig.env
        .settle_holding("everything but the switch save", &["rating-switch"], |_| false);
    assert_eq!(rig.stars("1.xmp"), Some(4), "switched on here");
    rig.env.settle();

    // Accepted before the switch off: still written.
    rig.rate(3);
    rig.env.vm.toggle_rating();
    rig.env.settle_holding("the switch save first", &[WRITE], |_| false);
    rig.env.settle();
    assert_eq!(rig.stars("1.xmp"), Some(3));
}

#[test]
fn a_switch_on_that_cannot_be_saved_leaves_rating_off() {
    let (mut rig, _, store) = settings_rig("{ damaged");
    rig.env.vm.set_metadata_writer(store.clone(), false);
    rig.env.vm.set_rating_store(store);
    rig.env.settle();

    rig.env.vm.toggle_rating();
    rig.env.settle();

    assert!(!rig.env.vm.rating_enabled());
    rig.rate(5);
    rig.env.settle();
    assert!(!rig.exists("1.xmp"));
}

#[test]
fn a_sidecar_the_parser_refuses_drops_the_remembered_badge() {
    let mut rig = reading_rig(&[("1.xmp", 5)], true);
    assert_eq!(rig.shown_stars("1.jpg"), Some(5));
    std::fs::write(rig.path("1.xmp"), "<not xmp").unwrap();
    let folder = rig.folder.clone();
    rig.env.open(&folder);

    assert_eq!(rig.shown_stars("1.jpg"), None);
    assert_eq!(rig.env.vm.overlay_model().metadata_badge_text, "");
}

#[test]
fn a_menu_choice_is_dropped_when_another_photo_is_on_screen() {
    let mut rig = Rig::new();
    let (_, _, opened_on) = rig.env.vm.rating_menu_state().unwrap();
    rig.env.vm.next();
    rig.env.settle();

    rig.env.vm.apply_metadata_from_menu(&opened_on, rating(5));
    rig.env.settle();

    assert!(rig.writer.calls().is_empty());
    assert_eq!(rig.env.vm.status_text(), not_run());

    let (_, _, opened_on) = rig.env.vm.rating_menu_state().unwrap();
    rig.env.vm.apply_metadata_from_menu(&opened_on, rating(4));
    rig.env.settle();
    assert_eq!(rig.stars("2.xmp"), Some(4));
}

// ---- Undo of rating changes (R6) ---------------------------------------------------------------------------------------------

impl Rig {
    fn undo(&mut self) {
        self.env.vm.undo();
        self.env.settle();
    }

    fn change(&mut self, change: XmpChange) {
        self.env.vm.apply_metadata(change, false);
        self.env.settle();
    }

    fn status(&mut self) -> String {
        self.env.vm.overlay_model().status_text.clone()
    }
}

#[test]
fn undo_right_after_the_key_puts_the_old_rating_back_once() {
    let mut rig = Rig::new();
    write_sidecar(&rig, "1.xmp", 2);
    rig.rate(5);
    rig.undo(); // The write is still waiting.

    assert_eq!(rig.stars("1.xmp"), Some(2));
    assert_eq!(rig.shown_stars("1.jpg"), Some(2));
    assert!(!rig.env.vm.is_file_action_in_progress());
    let undone = feature_texts::english(FeatureText::Undone {
        value: ValueText::Rating,
        file: "1.jpg",
    });
    assert_eq!(rig.status(), undone);

    rig.undo();
    assert_eq!(rig.stars("1.xmp"), Some(2), "one level");
    assert_eq!(rig.writer.calls().len(), 2);
}

#[test]
fn undo_restores_the_flag_and_the_label_it_replaced() {
    let mut rig = Rig::new();
    rig.writer.reads.store(true, Ordering::SeqCst);
    rig.change(XmpChange::Label(Some(Label::Red)));
    rig.change(XmpChange::Label(Some(Label::Blue)));
    rig.undo();
    assert_eq!(rig.sidecar("1.xmp").unwrap().label, Some(Label::Red));
    assert_eq!(rig.env.vm.metadata_value(&rig.path("1.jpg")).label, Some(Label::Red));

    rig.change(XmpChange::Flag(Flag::Picked));
    rig.undo();
    assert_eq!(rig.sidecar("1.xmp").unwrap().flag, Some(Flag::Unflagged));
    assert_eq!(rig.sidecar("1.xmp").unwrap().label, Some(Label::Red));
}

#[test]
fn a_key_that_changes_nothing_keeps_the_previous_undo() {
    let mut rig = Rig::new();
    rig.change(rating(4));
    rig.change(rating(4));
    rig.undo();
    assert_eq!(rig.stars("1.xmp"), Some(0));
}

#[test]
fn a_move_after_the_rating_is_undone_first_then_the_rating() {
    let mut rig = Rig::new();
    rig.rate(5);
    rig.env.vm.run_action(0);
    rig.env.settle();
    assert!(!rig.exists("1.jpg"));

    rig.undo();
    assert!(rig.exists("1.jpg"), "the move is newer");
    assert_eq!(rig.stars("1.xmp"), Some(5));

    rig.undo();
    assert_eq!(rig.stars("1.xmp"), Some(0));
}

#[test]
fn a_rating_after_the_move_is_undone_first_then_the_move() {
    let mut rig = Rig::new();
    rig.env.vm.run_action(0);
    rig.settle_holding_action();
    rig.rate(4); // 2.jpg, while the move still runs.
    rig.env.settle();

    rig.undo();
    assert_eq!(rig.stars("2.xmp"), Some(0));
    assert!(!rig.exists("1.jpg"), "the move stays");

    rig.undo();
    assert!(rig.exists("1.jpg"));
}

#[test]
fn a_value_changed_by_another_program_is_not_reverted() {
    let mut rig = Rig::new();
    rig.change(rating(5));
    write_sidecar(&rig, "1.xmp", 3);

    rig.undo();

    assert_eq!(rig.stars("1.xmp"), Some(3));
    let reason = feature_texts::english(FeatureText::ChangedSince);
    let refused = feature_texts::english(FeatureText::NotUndone {
        value: ValueText::Rating,
        file: "1.jpg",
        reason: &reason,
    });
    assert_eq!(rig.status(), refused);
}

#[test]
fn an_old_value_the_app_cannot_write_is_not_replaced_by_another() {
    let mut rig = Rig::new();
    write_sidecar(&rig, "1.xmp", 9);
    rig.change(rating(5));
    let writes = rig.writer.calls().len();

    rig.undo();

    assert_eq!(rig.stars("1.xmp"), Some(5));
    assert_eq!(rig.writer.calls().len(), writes);
}

#[test]
fn an_undo_that_waits_for_a_write_that_fails_reverts_nothing_else() {
    let mut rig = Rig::new();
    rig.env.vm.run_action(0);
    rig.env.settle();
    rig.writer.fail.store(true, Ordering::SeqCst);
    rig.rate(5);

    rig.undo();

    assert!(!rig.exists("1.jpg"), "the older move stays");
    assert!(!rig.env.vm.is_file_action_in_progress());
}

#[test]
fn a_key_pressed_while_an_undo_waits_is_refused_and_the_older_change_is_undone() {
    for move_on in [false, true] {
        let mut rig = Rig::new();
        rig.rate(5);
        rig.env.vm.undo(); // The write is still waiting.
        if move_on {
            rig.env.vm.next();
        }

        rig.env.vm.apply_metadata(rating(3), true);
        rig.env.settle();

        assert_eq!(rig.stars("1.xmp"), Some(0), "the five stars are undone");
        assert_eq!(rig.stars("2.xmp"), None, "the refused key wrote nothing");
        assert_eq!(rig.current(), if move_on { "2.jpg" } else { "1.jpg" });
        assert_eq!(rig.writer.calls().len(), 2);

        rig.change(rating(3));
        assert_eq!(rig.writer.calls().len(), 3, "keys run again after the undo");
    }
}

#[test]
fn undo_after_a_jpeg_renamed_alone_reverts_the_sidecar_it_left_behind() {
    let mut rig = Rig::with(&["1.jpg", "1.cr3", "2.cr3", "3.jpg", "3.cr3"], no_raw());
    write_sidecar(&rig, "2.xmp", 5);
    rig.change(rating(5));
    rig.env.vm.rename_current("2");
    rig.env.settle();
    assert!(rig.exists("2.jpg") && rig.exists("1.xmp"));
    rig.env.vm.next();
    rig.env.vm.run_action(0); // Takes the file Undo slot of the rename.
    rig.env.settle();

    rig.undo();
    rig.undo();

    assert_eq!(rig.stars("1.xmp"), Some(0));
    assert_eq!(rig.stars("2.xmp"), Some(5), "the sidecar of another photo");
}

#[test]
fn an_undo_that_fails_for_now_can_be_tried_again() {
    let mut rig = Rig::new();
    rig.env.vm.run_action(0);
    rig.env.settle();
    rig.change(rating(5)); // 2.jpg
    rig.writer.fail.store(true, Ordering::SeqCst);
    rig.undo();
    assert_eq!(rig.stars("2.xmp"), Some(5));

    rig.writer.fail.store(false, Ordering::SeqCst);
    rig.undo();

    assert_eq!(rig.stars("2.xmp"), Some(0));
    assert!(!rig.exists("1.jpg"), "the older move stays");
}

#[test]
fn a_label_is_undone_after_the_label_names_change() {
    let (mut rig, file, _) = settings_rig(ON);
    rig.change(XmpChange::Label(Some(Label::Blue)));
    rig.change(XmpChange::Label(Some(Label::Red)));
    let renamed = r#"{"version":1,"ratingEnabled":true,"labelNames":{"red":"Rouge","blue":"Bleu"}}"#;
    std::fs::write(file, renamed).unwrap();

    rig.undo();

    assert_eq!(rig.sidecar("1.xmp").unwrap().label, Some(Label::Blue));
    let undone = feature_texts::english(FeatureText::Undone {
        value: ValueText::Label,
        file: "1.jpg",
    });
    assert_eq!(rig.status(), undone);
}

/// The status line of a rating of 2.jpg that could not be undone.
fn rating_not_undone(reason: &str) -> String {
    feature_texts::english(FeatureText::NotUndone {
        value: ValueText::Rating,
        file: "2.jpg",
        reason,
    })
}

/// 1.jpg moved away, then 2.jpg rated five stars.
fn move_then_rate(rig: &mut Rig) {
    rig.env.vm.run_action(0);
    rig.env.settle();
    rig.change(rating(5));
    assert!(!rig.exists("1.jpg"));
    assert_eq!(rig.stars("2.xmp"), Some(5));
}

#[test]
fn an_undo_that_keeps_failing_is_tried_twice_and_then_the_older_move_is_undone() {
    let mut rig = Rig::new();
    move_then_rate(&mut rig);
    rig.writer.fail.store(true, Ordering::SeqCst);
    let failed = rating_not_undone(&feature_texts::english(FeatureText::Failed {
        detail: "scripted failure",
    }));

    for attempt in 1..=2 {
        rig.undo();
        assert_eq!(rig.status(), failed, "attempt {attempt}");
        assert!(!rig.exists("1.jpg"), "the older move stays, attempt {attempt}");
    }
    let writes = rig.writer.calls().len();

    rig.undo();

    assert!(rig.exists("1.jpg"));
    assert_eq!(rig.writer.calls().len(), writes, "no third attempt");
}

#[test]
fn an_undo_refused_by_the_parser_does_not_block_the_older_move() {
    let mut rig = Rig::new();
    move_then_rate(&mut rig);
    std::fs::write(rig.path("2.xmp"), "<not xmp").unwrap();

    rig.undo();
    assert!(rig.status().starts_with("Rating of 2.jpg was not undone: "));
    assert!(!rig.exists("1.jpg"));

    rig.undo();
    assert!(rig.exists("1.jpg"));
}

#[test]
fn an_undo_under_settings_that_are_not_understood_does_not_block_the_older_move() {
    let (mut rig, file, _) = settings_rig(ON);
    move_then_rate(&mut rig);
    std::fs::write(file, "{ damaged").unwrap();

    rig.undo();
    let reason = feature_texts::english(FeatureText::SettingsNotUnderstood);
    assert_eq!(rig.status(), rating_not_undone(&reason));
    assert!(!rig.exists("1.jpg"));

    rig.undo();
    assert!(rig.exists("1.jpg"));
}

#[test]
fn a_failed_undo_is_told_even_with_a_newer_key_on_its_way() {
    struct WritesButNeverUndoes;
    impl MetadataWriter for WritesButNeverUndoes {
        fn write(
            &self,
            _photo: &str,
            change: &XmpChange,
            expected: Option<&XmpChange>,
        ) -> Result<Replaced, MetadataFailure> {
            if expected.is_some() {
                return Err(MetadataFailure::Folder(io::Error::other("scripted failure")));
            }
            Ok(Replaced::Value {
                previous: rating(0),
                written: change.clone(),
            })
        }
    }
    let jobs = Arc::new(Jobs::default());
    let reports = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&reports);
    let mut coordinator = MetadataCoordinator::new(Arc::new(WritesButNeverUndoes), jobs.clone(), move |event| {
        lock(&sink).push(event);
    });
    let run = || {
        let job = lock(&jobs.0).pop().expect("a drain job");
        job();
    };
    coordinator.submit(r"C:\p\a.cr3", rating(1));
    run();
    let written = lock(&reports).remove(0);
    assert!(coordinator.complete(written).is_none());
    let record = coordinator.take_undo().expect("the write can be undone");
    coordinator.submit_undo(&record, rating(0));
    run();
    coordinator.submit(r"C:\p\a.cr3", rating(2));
    let failed = lock(&reports).remove(0);

    let not_saved = coordinator.complete(failed).expect("the failed undo is told");
    assert!(not_saved.undo);
}

// ---- an export reads the sidecar ------------------------------------------------------------------------------------

/// Notes of every export whether the sidecar of its photo was there.
#[derive(Default)]
struct Exports(Mutex<Vec<bool>>);

impl JpegExporter for Exports {
    fn export(
        &self,
        request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        lock(&self.0).push(Path::new(&request.source).with_extension("xmp").exists());
        Ok(Exported {
            path: PathBuf::from("Export").join("1.jpg"),
            width: 1,
            height: 1,
            bytes: 1,
            preview_only: false,
            levels16: None,
            notes: Vec::new(),
        })
    }
}

/// An export asked for while the rating of the photo is still to be written.
fn exporting_behind_a_write() -> (Rig, Arc<Exports>) {
    let mut rig = Rig::new();
    let exports = Arc::new(Exports::default());
    rig.env.vm.set_exporter(exports.clone());
    rig.rate(3);
    rig.env.vm.export_current();
    assert!(rig.env.vm.is_exporting(), "it is the running export at once");
    rig.settle_holding_writes();
    assert!(lock(&exports.0).is_empty(), "the sidecar is not written yet");
    assert!(rig.env.vm.is_exporting());
    (rig, exports)
}

#[test]
fn an_export_starts_once_the_writes_of_its_photo_are_done() {
    let (mut rig, exports) = exporting_behind_a_write();

    rig.env.settle();

    assert_eq!(*lock(&exports.0), [true]);
    assert!(!rig.env.vm.is_exporting());
}

#[test]
fn a_cancel_ends_an_export_that_waits_for_a_write() {
    let (mut rig, exports) = exporting_behind_a_write();

    assert!(rig.env.vm.cancel_export());
    rig.settle_holding_writes();

    assert!(!rig.env.vm.is_exporting(), "it does not wait for the write to end");
    rig.env.settle();
    assert!(lock(&exports.0).is_empty());
    assert_eq!(rig.stars("1.xmp"), Some(3));
}

#[test]
fn a_close_drops_an_export_that_waits_and_waits_for_the_write() {
    let (mut rig, exports) = exporting_behind_a_write();
    let (ran, waiter) = flag_waiter();

    assert!(rig.env.vm.defer_close_for_file_action());
    assert!(!rig.env.vm.when_file_action_idle(waiter));
    rig.settle_holding_writes();
    assert!(!rig.env.vm.is_exporting());
    assert!(!ran.load(Ordering::SeqCst));

    rig.env.settle();
    assert!(ran.load(Ordering::SeqCst));
    assert!(lock(&exports.0).is_empty());
    assert_eq!(rig.stars("1.xmp"), Some(3));
}

// ---- auto-advance, what the last key did, and Undo going back -----------------------------------------------------------------

/// The key path of a 3 star key, with or without Shift.
fn three_stars_key(rig: &mut Rig, shift: bool) {
    let command = ReviewCommand::metadata(&rating(3), shift).expect("a rating key");
    rig.env.vm.apply_metadata_command(command);
    rig.env.settle();
}

#[test]
fn with_auto_advance_a_bare_key_moves_on_and_shift_stays() {
    for (auto, shift, current) in [
        (false, false, "1.jpg"),
        (false, true, "2.jpg"),
        (true, false, "2.jpg"),
        (true, true, "1.jpg"),
    ] {
        let mut rig = Rig::new();
        if auto {
            rig.env.vm.toggle_auto_advance();
        }

        three_stars_key(&mut rig, shift);

        assert_eq!(rig.current(), current, "auto {auto}, shift {shift}");
        assert_eq!(rig.stars("1.xmp"), Some(3));
        let said = rig.env.vm.status_text().contains("3 stars: 1.jpg");
        assert_eq!(said, current == "2.jpg", "the line names the photo left behind");
    }
}

#[test]
fn a_menu_choice_never_moves_on_with_auto_advance() {
    let mut rig = Rig::new();
    rig.env.vm.toggle_auto_advance();

    let photo = rig.path("1.jpg");
    rig.env.vm.apply_metadata_from_menu(&photo, rating(2));
    rig.env.settle();

    assert_eq!(rig.current(), "1.jpg");
    assert_eq!(rig.stars("1.xmp"), Some(2));
}

#[test]
fn undo_of_a_rating_goes_back_to_the_photo_it_changed() {
    let mut rig = Rig::new();
    three_stars_key(&mut rig, true);
    assert_eq!(rig.current(), "2.jpg");

    rig.env.vm.undo();
    rig.env.settle();

    assert_eq!(rig.current(), "1.jpg");
}

#[test]
fn a_step_that_stays_says_which_end_of_the_folder_it_is() {
    let mut rig = Rig::new();

    rig.env.vm.previous();
    rig.env.settle();
    assert!(rig.env.vm.status_text().contains("First photo."));

    rig.env.vm.last();
    rig.env.settle();
    assert!(
        !rig.env.vm.status_text().contains("photo."),
        "a step that moves says nothing"
    );

    rig.env.vm.next();
    rig.env.settle();
    assert!(rig.env.vm.status_text().contains("Last photo."));
    assert_eq!(rig.current(), "3.jpg");
}

#[test]
fn a_move_says_where_the_photo_went_and_the_next_step_clears_it() {
    let mut rig = Rig::new();

    rig.env.vm.run_action(0);
    rig.env.settle();

    let line = rig.env.vm.status_text();
    assert!(line.contains("Moved 1.jpg to "), "{line}");
    assert!(line.contains("Ctrl+Z"), "{line}");

    rig.env.vm.next();
    rig.env.settle();
    assert!(!rig.env.vm.status_text().contains("Moved 1.jpg"));
}

#[test]
fn a_rating_key_with_rating_off_says_where_to_turn_it_on_and_changes_nothing() {
    let mut rig = Rig::new();
    rig.env.vm.set_rating_enabled(false);
    assert!(rig.env.vm.route_state().rating_hint);

    rig.env.vm.apply_metadata_command(ReviewCommand::RATING_OFF_HINT);
    rig.env.settle();

    assert!(rig.env.vm.status_text().contains("Rating is off."));
    assert!(!rig.exists("1.xmp"));
}
