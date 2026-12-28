//! Rust-only: `pr_app::coordinators::library_scan` (the scan of library folders). No C# twin. The folders are a fake
//! file system, the index a `TempRoot`; no test waits for time or for a thread.

use std::collections::{HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::library_scan::{LibraryScanWorker, LibraryScanner, ScanEvent, ScanOptions, ScanSummary};
use pr_app::coordinators::metadata_index::{CheckedMetadataSource, ExifReaders, PhotoMetadataSource, PreloadGate};
use pr_app::coordinators::zoom_detail::{BackgroundJob, BackgroundRunner};
use pr_core::abstractions::{
    AppendStream, FileStat, FileSystem, ReadSeek, SkippedEntry, SkippedKind, SourceReadPriority,
};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::index::{LibraryFollow, LibraryStore, Shard, Staleness, shard_file_name};
use pr_core::library::meta::{ExifMeta, Stars, XmpMeta};
use pr_core::metadata::{LabelNames, Rating, XmpChange};
use pr_core::sync::CancelToken;
use pr_imaging::metadata_reader::{ExifRead, ExifReader};
use pr_test_support::{FakeClock, FakeFileSystem, FsOp, HookFileSystem, RecordingLog, TempRoot};

const ROOT: &str = r"D:\Lib";
const OPTIONS: ScanOptions = ScanOptions {
    raw_enabled: true,
    webp_heic_enabled: false,
    jpeg_xmp: false,
};

type Hook = Box<dyn FnMut(&str) + Send>;

/// Every photo has ISO 100 and three stars, unless it is in `failing`.
#[derive(Default)]
struct FakeSource {
    /// The file names whose EXIF was asked for.
    reads: Mutex<Vec<String>>,
    /// The JPEG switch of each XMP read.
    embedded: Mutex<Vec<bool>>,
    failing: Mutex<HashSet<String>>,
    on_read: Mutex<Option<Hook>>,
}

impl FakeSource {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.reads.lock().expect("reads"))
    }
}

fn file_name(photo: &str) -> String {
    photo.rsplit('\\').next().unwrap_or(photo).to_owned()
}

impl CheckedMetadataSource for FakeSource {
    fn stored_label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn try_exif(&self, photo: &str) -> io::Result<Option<ExifMeta>> {
        let name = file_name(photo);
        self.reads.lock().expect("reads").push(name.clone());
        if let Some(hook) = self.on_read.lock().expect("hook").as_mut() {
            hook(&name);
        }
        Ok(Some(ExifMeta {
            iso: Some(100),
            ..ExifMeta::default()
        }))
    }

    fn try_xmp(
        &self,
        photo: &str,
        _sidecar: Option<&Path>,
        _names: &LabelNames,
        embedded: bool,
    ) -> io::Result<XmpMeta> {
        self.embedded.lock().expect("embedded").push(embedded);
        if self.failing.lock().expect("failing").contains(&file_name(photo)) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        Ok(XmpMeta {
            rating: Stars::from_value(3),
            ..XmpMeta::default()
        })
    }
}

/// Idle, unless `busy`; then it cancels `stop` at the third wait.
#[derive(Default)]
struct FakeGate {
    busy: bool,
    waits: AtomicUsize,
    stop: CancelToken,
}

impl PreloadGate for FakeGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        if self.waits.fetch_add(1, Ordering::SeqCst) == 2 {
            self.stop.cancel();
        }
        !self.busy
    }
}

struct Fixture {
    _temp: TempRoot,
    disk: Arc<FakeFileSystem>,
    source: Arc<FakeSource>,
    clock: Arc<FakeClock>,
    store: Arc<LibraryStore>,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let temp = TempRoot::new(label);
        let store = Arc::new(LibraryStore::new(
            Arc::new(PhysicalFileSystem),
            Arc::new(RecordingLog::new()),
            temp.join("library.json"),
            temp.join("library-index"),
        ));
        Self {
            _temp: temp,
            disk: Arc::new(FakeFileSystem::new()),
            source: Arc::new(FakeSource::default()),
            clock: Arc::new(FakeClock::new()),
            store,
        }
    }

    fn add(&self, relative: &str, data: &[u8]) {
        self.disk.add_file(PathBuf::from(ROOT).join(relative), data);
    }

    fn scanner_over(&self, file_system: Arc<dyn FileSystem>, gate: Arc<dyn PreloadGate>) -> LibraryScanner {
        LibraryScanner::new(
            file_system,
            self.source.clone(),
            gate,
            Arc::clone(&self.store),
            self.clock.clone(),
            Arc::new(RecordingLog::new()),
        )
    }

    fn scanner_reading(&self, source: Arc<dyn CheckedMetadataSource>) -> LibraryScanner {
        LibraryScanner::new(
            self.disk.clone(),
            source,
            Arc::new(FakeGate::default()),
            Arc::clone(&self.store),
            self.clock.clone(),
            Arc::new(RecordingLog::new()),
        )
    }

    fn scanner(&self) -> LibraryScanner {
        self.scanner_over(self.disk.clone(), Arc::new(FakeGate::default()))
    }

    fn scan_with(&self, options: ScanOptions, cancel: &CancelToken) -> ScanSummary {
        self.scanner().scan(&[ROOT.to_owned()], options, cancel, &mut |_| {})
    }

    fn scan(&self) -> ScanSummary {
        self.scan_with(OPTIONS, &CancelToken::new())
    }

    fn shard(&self) -> Option<Shard> {
        self.store.read_shard(ROOT).expect("shard")
    }

    /// `(name, unread)` of the stored photos of the root.
    fn stored(&self) -> Vec<(String, bool)> {
        self.shard()
            .expect("stored")
            .photos
            .iter()
            .map(|record| (record.name().to_owned(), record.is_unread()))
            .collect()
    }
}

fn named(names: &[(&str, bool)]) -> Vec<(String, bool)> {
    names
        .iter()
        .map(|(name, unread)| ((*name).to_owned(), *unread))
        .collect()
}

#[test]
fn a_second_scan_reads_only_what_changed() {
    let fixture = Fixture::new("scan-again");
    fixture.add("a.jpg", b"a");
    fixture.add("b.jpg", b"b");
    fixture.add("notes.txt", b"n");
    fixture.add(r"sub\c.jpg", b"c");

    let first = fixture.scan();
    assert_eq!(
        (first.folders, first.photos, first.to_read, first.read, first.failed),
        (2, 3, 3, 3, 0)
    );
    assert_eq!(fixture.source.take(), ["a.jpg", "b.jpg", "c.jpg"]);

    let second = fixture.scan();
    assert_eq!((second.photos, second.to_read, second.read), (3, 0, 0));
    assert!(fixture.source.take().is_empty());

    fixture.add("b.jpg", b"bigger");
    assert_eq!(fixture.scan().read, 1);
    assert_eq!(fixture.source.take(), ["b.jpg"]);
}

#[test]
fn a_stopped_scan_keeps_what_it_read_and_the_next_one_continues() {
    let fixture = Fixture::new("scan-stop");
    for name in ["a.jpg", "b.jpg", "c.jpg"] {
        fixture.add(name, b"x");
    }
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    *fixture.source.on_read.lock().expect("hook") = Some(Box::new(move |_: &str| stop.cancel()));

    let stopped = fixture.scan_with(OPTIONS, &cancel);
    assert!(stopped.canceled);
    assert_eq!(stopped.read, 1);
    assert_eq!(fixture.source.take(), ["a.jpg"]);
    assert_eq!(
        fixture.stored(),
        named(&[("a.jpg", false), ("b.jpg", true), ("c.jpg", true)])
    );

    *fixture.source.on_read.lock().expect("hook") = None;
    let continued = fixture.scan();
    assert!(!continued.canceled);
    assert_eq!(fixture.source.take(), ["b.jpg", "c.jpg"]);
}

#[test]
fn a_photo_that_could_not_be_read_stays_unknown_and_is_tried_again() {
    let fixture = Fixture::new("scan-error");
    fixture.add("a.jpg", b"a");
    fixture.add("b.jpg", b"b");
    fixture
        .source
        .failing
        .lock()
        .expect("failing")
        .insert("b.jpg".to_owned());

    let first = fixture.scan();
    assert_eq!((first.read, first.failed), (1, 1));
    assert_eq!(fixture.stored(), named(&[("a.jpg", false), ("b.jpg", true)]));
    let shard = fixture.shard().expect("stored");
    assert!(shard.photos[1].meta().xmp.ready().is_none(), "not stored as unrated");
    fixture.source.take();

    fixture.source.failing.lock().expect("failing").clear();
    assert_eq!(fixture.scan().read, 1);
    assert_eq!(fixture.source.take(), ["b.jpg"]);
    assert_eq!(fixture.stored(), named(&[("a.jpg", false), ("b.jpg", false)]));
}

#[test]
fn the_sidecar_stamp_follows_all_names_of_the_folder() {
    // With RAW off the RAW is no photo, yet the JPEG still shows its sidecar.
    for raw_enabled in [true, false] {
        let fixture = Fixture::new("scan-sidecar");
        fixture.add("a.jpg", b"j");
        fixture.add("a.cr2", b"r");
        fixture.add("a.xmp", b"1");
        let options = ScanOptions { raw_enabled, ..OPTIONS };
        fixture.scan_with(options, &CancelToken::new());
        fixture.source.take();

        fixture.add("a.xmp", b"changed");
        fixture.scan_with(options, &CancelToken::new());

        let expected: &[&str] = if raw_enabled { &["a.cr2", "a.jpg"] } else { &["a.jpg"] };
        assert_eq!(fixture.source.take(), expected, "raw {raw_enabled}");
    }
}

#[test]
fn a_junction_back_to_the_root_is_walked_once() {
    let fixture = Fixture::new("scan-loop");
    fixture.add("a.jpg", b"a");
    let hooked = Arc::new(HookFileSystem::new(fixture.disk.clone()));
    hooked.add_reparse_point(PathBuf::from(ROOT).join("loop"), ROOT);

    let summary = fixture.scanner_over(hooked, Arc::new(FakeGate::default())).scan(
        &[ROOT.to_owned()],
        OPTIONS,
        &CancelToken::new(),
        &mut |_| {},
    );

    assert_eq!((summary.folders, summary.skipped_folders, summary.read), (1, 1, 1));
}

#[test]
fn output_and_hidden_folders_are_left_out_but_not_an_added_one() {
    let fixture = Fixture::new("scan-skip");
    for name in [r"EXPORT\x.jpg", r"merged\y.jpg", r"secret\z.jpg", r"keep\k.jpg"] {
        fixture.add(name, b"x");
    }
    fixture.disk.set_hidden(PathBuf::from(ROOT).join("secret"));
    fixture.disk.set_hidden(ROOT);

    let summary = fixture.scan();

    assert_eq!((summary.folders, summary.skipped_folders), (2, 3));
    assert_eq!(fixture.source.take(), ["k.jpg"]);
}

#[test]
fn folders_below_the_depth_limit_are_left_out() {
    let fixture = Fixture::new("scan-deep");
    let mut folder = PathBuf::from(ROOT);
    for _ in 0..17 {
        folder.push("d");
    }
    fixture.disk.add_dir(&folder);

    let summary = fixture.scan();

    // The root and 16 levels below it.
    assert_eq!((summary.folders, summary.skipped_folders), (17, 1));
}

#[test]
fn a_missing_root_keeps_its_index() {
    let fixture = Fixture::new("scan-offline");
    fixture.add("a.jpg", b"a");
    fixture.scan();

    let gone = Arc::new(FakeFileSystem::new());
    let summary = fixture.scanner_over(gone, Arc::new(FakeGate::default())).scan(
        &[ROOT.to_owned()],
        OPTIONS,
        &CancelToken::new(),
        &mut |_| {},
    );

    assert_eq!((summary.folders, summary.unreadable_folders), (0, 1));
    assert_eq!(fixture.stored(), named(&[("a.jpg", false)]));
}

#[test]
fn a_folder_that_cannot_be_listed_keeps_its_index() {
    let fixture = Fixture::new("scan-unlisted");
    fixture.add("a.jpg", b"a");
    fixture.scan();

    fixture
        .disk
        .fail(FsOp::EnumerateFiles, ROOT, io::ErrorKind::PermissionDenied);
    let summary = fixture.scan();

    assert_eq!(summary.unreadable_folders, 1);
    assert_eq!(fixture.stored(), named(&[("a.jpg", false)]));
}

#[test]
fn a_long_folder_is_written_after_a_minute() {
    for (seconds, written) in [(59, false), (60, true)] {
        let fixture = Fixture::new("scan-minute");
        fixture.add("a.jpg", b"a");
        fixture.add("b.jpg", b"b");
        let seen = Arc::new(Mutex::new(None));
        let (clock, store, seen_by_hook) = (fixture.clock.clone(), fixture.store.clone(), seen.clone());
        *fixture.source.on_read.lock().expect("hook") = Some(Box::new(move |name: &str| {
            if name == "a.jpg" {
                clock.advance_seconds(seconds);
            } else {
                *seen_by_hook.lock().expect("seen") = Some(store.read_shard(ROOT).expect("shard").is_some());
            }
        }));

        fixture.scan();

        assert_eq!(*seen.lock().expect("seen"), Some(written), "after {seconds} s");
    }
}

#[test]
fn a_busy_preload_holds_the_scan_until_it_is_stopped() {
    let fixture = Fixture::new("scan-gate");
    fixture.add("a.jpg", b"a");
    let gate = Arc::new(FakeGate {
        busy: true,
        ..FakeGate::default()
    });
    let scanner = fixture.scanner_over(fixture.disk.clone(), gate.clone());

    let summary = scanner.scan(&[ROOT.to_owned()], OPTIONS, &gate.stop, &mut |_| {});

    assert!(summary.canceled);
    assert_eq!(gate.waits.load(Ordering::SeqCst), 3);
    assert_eq!(fixture.disk.count(FsOp::EnumerateFiles), 0);
}

#[derive(Default)]
struct QueuedRunner(Mutex<VecDeque<BackgroundJob>>);

impl QueuedRunner {
    fn run_all(&self) {
        loop {
            let job = self.0.lock().expect("jobs").pop_front();
            let Some(job) = job else { return };
            job();
        }
    }
}

impl BackgroundRunner for QueuedRunner {
    fn run(&self, _name: &'static str, job: BackgroundJob) {
        self.0.lock().expect("jobs").push_back(job);
    }
}

#[test]
fn the_worker_runs_one_scan_at_a_time_and_stops_it_on_request() {
    let fixture = Fixture::new("scan-worker");
    fixture.add("a.jpg", b"a");
    let runner = Arc::new(QueuedRunner::default());
    let mut worker = LibraryScanWorker::new(Arc::new(fixture.scanner()), runner.clone());
    let finished = Arc::new(Mutex::new(Vec::new()));
    let report = || {
        let finished = finished.clone();
        move |event: ScanEvent| {
            if let ScanEvent::Finished(summary) = event {
                finished.lock().expect("finished").push(summary);
            }
        }
    };

    assert!(worker.start(vec![ROOT.to_owned()], OPTIONS, report()));
    worker.stop();
    // Stopped, but not ended yet.
    assert!(!worker.start(vec![ROOT.to_owned()], OPTIONS, report()));
    runner.run_all();
    assert!(!worker.is_running());
    assert!(fixture.source.take().is_empty());

    assert!(worker.start(vec![ROOT.to_owned()], OPTIONS, report()));
    runner.run_all();

    let finished = finished.lock().expect("finished");
    assert_eq!(finished.len(), 2);
    assert!(finished[0].canceled);
    assert_eq!((finished[1].canceled, finished[1].read), (false, 1));
}

struct FixedExif(ExifRead);

impl ExifReader for FixedExif {
    fn read_exif(&self, _path: &str, _priority: SourceReadPriority) -> ExifRead {
        self.0.clone()
    }
}

fn photo_source(disk: Arc<FakeFileSystem>, read: ExifRead) -> PhotoMetadataSource {
    source_reading(disk, Arc::new(FixedExif(read)))
}

fn source_reading(disk: Arc<FakeFileSystem>, reader: Arc<dyn ExifReader>) -> PhotoMetadataSource {
    PhotoMetadataSource::new(
        disk,
        Arc::new(LabelNames::default),
        // A cache may describe an older file: the stored values never come from it.
        Box::new(|_: &str| Some(ExifRead::Absent)),
        ExifReaders {
            jpeg: reader.clone(),
            raw: reader.clone(),
            other: reader,
        },
    )
}

#[test]
fn a_failed_header_read_is_an_error_and_not_no_exif() {
    let disk = Arc::new(FakeFileSystem::new());

    assert!(
        photo_source(disk.clone(), ExifRead::Failed)
            .try_exif(r"D:\P\a.jpg")
            .is_err()
    );
    let absent = photo_source(disk, ExifRead::Absent).try_exif(r"D:\P\a.jpg");
    assert_eq!(absent.expect("read"), None);
}

const FIVE_STARS: &[u8] = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="5"/></rdf:RDF></x:xmpmeta>"#;

#[test]
fn a_sidecar_that_cannot_be_read_or_parsed_is_an_error_and_not_unrated() {
    const RAW: &str = r"D:\P\a.cr2";
    const SIDECAR: &str = r"D:\P\a.xmp";
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(RAW, b"r");
    let source = photo_source(disk.clone(), ExifRead::Absent);
    let names = LabelNames::default();
    let listed = Some(Path::new(SIDECAR));
    let stars = || source.try_xmp(RAW, listed, &names, false).map(|xmp| xmp.rating.value());

    let none = source.try_xmp(RAW, None, &names, false).expect("no sidecar");
    assert_eq!(none.rating.value(), 0);
    assert!(stars().is_err(), "listed, then gone");

    disk.add_file(SIDECAR, FIVE_STARS);
    assert_eq!(stars().expect("rated"), 5);

    disk.fail_locked(FsOp::OpenRead, SIDECAR);
    assert!(stars().is_err());
    disk.clear_faults();

    disk.add_file(SIDECAR, b"<broken");
    assert!(stars().is_err());
}

#[test]
fn damaged_xmp_inside_a_jpeg_is_an_error_only_while_the_switch_is_on() {
    const PHOTO: &str = r"D:\P\a.jpg";
    let mut payload = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
    payload.extend_from_slice(b"<broken");
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
    jpeg.extend_from_slice(&u16::try_from(payload.len() + 2).expect("length").to_be_bytes());
    jpeg.extend_from_slice(&payload);
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(PHOTO, &jpeg);
    let source = photo_source(disk, ExifRead::Absent);
    let names = LabelNames::default();

    assert!(source.try_xmp(PHOTO, None, &names, true).is_err());
    assert!(source.try_xmp(PHOTO, None, &names, false).is_ok());
}

/// Deletes `gone` while the header of a photo is read, as a drive that is pulled out.
struct Unplug {
    disk: Arc<FakeFileSystem>,
    gone: PathBuf,
}

impl ExifReader for Unplug {
    fn read_exif(&self, _path: &str, _priority: SourceReadPriority) -> ExifRead {
        self.disk.delete(&self.gone).expect("delete");
        ExifRead::Absent
    }
}

#[test]
fn a_photo_or_sidecar_that_goes_away_while_it_is_read_leaves_the_photo_unread() {
    for gone in ["a.cr2", "a.xmp"] {
        let fixture = Fixture::new("scan-unplug");
        fixture.add("a.cr2", b"r");
        fixture.add("a.xmp", FIVE_STARS);
        let reader = Arc::new(Unplug {
            disk: fixture.disk.clone(),
            gone: PathBuf::from(ROOT).join(gone),
        });
        let source = Arc::new(source_reading(fixture.disk.clone(), reader));

        let summary =
            fixture
                .scanner_reading(source)
                .scan(&[ROOT.to_owned()], OPTIONS, &CancelToken::new(), &mut |_| {});

        assert_eq!((summary.read, summary.failed), (0, 1), "{gone} gone");
        assert_eq!(fixture.stored(), named(&[("a.cr2", true)]), "{gone} gone");
    }
}

/// The listing breaks off before the sidecars; the fake file system cannot fail part-way.
struct BrokenListing(Arc<FakeFileSystem>);

/// Runs `job` right after the first question whether `folder` is there, as another window would.
struct Meanwhile {
    disk: Arc<FakeFileSystem>,
    folder: PathBuf,
    job: Mutex<Option<BackgroundJob>>,
}

impl FileSystem for BrokenListing {
    fn enumerate_files_with_stat(
        &self,
        directory: &Path,
        include: &dyn Fn(&Path) -> bool,
        on_skipped: &mut dyn FnMut(SkippedEntry),
    ) -> io::Result<Vec<(PathBuf, Option<FileStat>)>> {
        let mut files = self.0.enumerate_files_with_stat(directory, include, &mut |_| {})?;
        files.retain(|(path, _)| path.extension().is_none_or(|extension| extension != "xmp"));
        on_skipped(SkippedEntry {
            path: directory.to_path_buf(),
            reason: "the drive stopped answering".to_owned(),
            kind: SkippedKind::ListingInterrupted,
        });
        Ok(files)
    }

    fn file_exists(&self, path: &Path) -> bool {
        self.0.file_exists(path)
    }

    fn directory_exists(&self, path: &Path) -> bool {
        self.0.directory_exists(path)
    }

    fn get_file_stat(&self, path: &Path) -> Option<FileStat> {
        self.0.get_file_stat(path)
    }

    fn move_file(&self, source: &Path, destination: &Path) -> io::Result<()> {
        self.0.move_file(source, destination)
    }

    fn copy_file(&self, source: &Path, destination: &Path) -> io::Result<()> {
        self.0.copy_file(source, destination)
    }

    fn delete(&self, path: &Path) -> io::Result<()> {
        self.0.delete(path)
    }

    fn open_read_shared(&self, path: &Path, buffer_size: usize) -> io::Result<Box<dyn ReadSeek>> {
        self.0.open_read_shared(path, buffer_size)
    }

    fn open_append(&self, path: &Path, durable: bool) -> io::Result<Box<dyn AppendStream>> {
        self.0.open_append(path, durable)
    }

    fn write_all_text_atomic(&self, path: &Path, text: &str, durable: bool) -> io::Result<()> {
        self.0.write_all_text_atomic(path, text, durable)
    }

    fn read_all_text(&self, path: &Path) -> io::Result<String> {
        self.0.read_all_text(path)
    }

    fn enumerate_files(&self, directory: &Path, pattern: &str) -> io::Result<Vec<PathBuf>> {
        self.0.enumerate_files(directory, pattern)
    }

    fn enumerate_directories(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        self.0.enumerate_directories(directory)
    }

    fn create_directory(&self, path: &Path) -> io::Result<()> {
        self.0.create_directory(path)
    }
}

impl FileSystem for Meanwhile {
    fn file_exists(&self, path: &Path) -> bool {
        self.disk.file_exists(path)
    }

    fn directory_exists(&self, path: &Path) -> bool {
        let there = self.disk.directory_exists(path);
        if path == self.folder
            && let Some(job) = self.job.lock().expect("job").take()
        {
            job();
        }
        there
    }

    fn get_file_stat(&self, path: &Path) -> Option<FileStat> {
        self.disk.get_file_stat(path)
    }

    fn move_file(&self, source: &Path, destination: &Path) -> io::Result<()> {
        self.disk.move_file(source, destination)
    }

    fn copy_file(&self, source: &Path, destination: &Path) -> io::Result<()> {
        self.disk.copy_file(source, destination)
    }

    fn delete(&self, path: &Path) -> io::Result<()> {
        self.disk.delete(path)
    }

    fn open_read_shared(&self, path: &Path, buffer_size: usize) -> io::Result<Box<dyn ReadSeek>> {
        self.disk.open_read_shared(path, buffer_size)
    }

    fn open_append(&self, path: &Path, durable: bool) -> io::Result<Box<dyn AppendStream>> {
        self.disk.open_append(path, durable)
    }

    fn write_all_text_atomic(&self, path: &Path, text: &str, durable: bool) -> io::Result<()> {
        self.disk.write_all_text_atomic(path, text, durable)
    }

    fn read_all_text(&self, path: &Path) -> io::Result<String> {
        self.disk.read_all_text(path)
    }

    fn enumerate_files(&self, directory: &Path, pattern: &str) -> io::Result<Vec<PathBuf>> {
        self.disk.enumerate_files(directory, pattern)
    }

    fn enumerate_directories(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        self.disk.enumerate_directories(directory)
    }

    fn create_directory(&self, path: &Path) -> io::Result<()> {
        self.disk.create_directory(path)
    }
}

#[test]
fn an_interrupted_listing_reads_no_photo_and_stores_it_unread() {
    let fixture = Fixture::new("scan-interrupted");
    fixture.add("a.cr2", b"r");
    fixture.add("a.xmp", FIVE_STARS);
    let broken = Arc::new(BrokenListing(fixture.disk.clone()));

    let summary = fixture.scanner_over(broken, Arc::new(FakeGate::default())).scan(
        &[ROOT.to_owned()],
        OPTIONS,
        &CancelToken::new(),
        &mut |_| {},
    );

    assert_eq!(
        (
            summary.to_read,
            summary.read,
            summary.failed,
            summary.unreadable_folders
        ),
        (1, 0, 1, 1)
    );
    assert!(fixture.source.take().is_empty());
    assert_eq!(fixture.stored(), named(&[("a.cr2", true)]));
}

#[test]
fn a_scan_opens_only_listed_sidecars_and_lists_a_folder_once() {
    let fixture = Fixture::new("scan-listing");
    fixture.add("a.cr2", b"r");
    fixture.add("a.jpg", b"j");
    fixture.add("a.xmp", FIVE_STARS);
    fixture.add("b.jpg", b"j");
    let source = Arc::new(photo_source(fixture.disk.clone(), ExifRead::Absent));

    let summary = fixture
        .scanner_reading(source)
        .scan(&[ROOT.to_owned()], OPTIONS, &CancelToken::new(), &mut |_| {});

    assert_eq!((summary.read, summary.failed), (3, 0));
    assert_eq!(fixture.disk.count(FsOp::EnumerateFiles), 1);
    // The sidecar of the RAW and of its JPEG; `b` has none, so nothing is tried for it.
    assert_eq!(fixture.disk.count(FsOp::OpenRead), 2);
}

#[test]
fn the_jpeg_switch_reaches_the_source_and_reads_the_jpeg_files_again() {
    let fixture = Fixture::new("scan-switch");
    for name in ["a.jpg", "b.cr2", "c.png"] {
        fixture.add(name, b"x");
    }
    fixture.scan();
    fixture.source.take();
    fixture.source.embedded.lock().expect("embedded").clear();
    let on = ScanOptions {
        jpeg_xmp: true,
        ..OPTIONS
    };

    assert_eq!(fixture.scan_with(on, &CancelToken::new()).read, 1);
    assert_eq!(fixture.source.take(), ["a.jpg"]);
    assert_eq!(*fixture.source.embedded.lock().expect("embedded"), [true]);
    assert!(fixture.shard().expect("stored").marks.jpeg_xmp);
    assert_eq!(fixture.scan_with(on, &CancelToken::new()).read, 0);
}

#[test]
fn a_complete_scan_clears_the_needs_update_mark() {
    let fixture = Fixture::new("scan-stale");
    fixture.add("a.jpg", b"a");
    fixture.scan();
    let mut shard = fixture.shard().expect("stored");
    shard.stale = Staleness {
        pending: 1,
        reread: true,
    };
    fixture.store.write_shard(&shard).expect("write");

    fixture.scan();

    assert!(!fixture.shard().expect("stored").needs_update());
}

#[test]
fn a_change_the_app_makes_while_a_folder_is_listed_leaves_it_asking_for_an_update() {
    let fixture = Fixture::new("scan-followed");
    fixture.add("a.jpg", b"a");
    fixture.add("b.jpg", b"b");
    fixture.store.add_root(ROOT).expect("root");
    fixture.scan();
    // Something to write.
    fixture.add("b.jpg", b"bigger");

    let follow = LibraryFollow::new(Arc::clone(&fixture.store));
    let photo = PathBuf::from(ROOT).join("a.jpg").to_string_lossy().into_owned();
    let hooked = Arc::new(HookFileSystem::new(fixture.disk.clone()));
    hooked.set_enumerate_files_hook(Some(Arc::new(move |_: &Path| {
        let change = XmpChange::Rating(Rating::new(5).expect("stars"));
        follow.changed(&photo, &change, false);
        follow.mark();
        follow.flush();
        None
    })));

    let summary = fixture.scanner_over(hooked, Arc::new(FakeGate::default())).scan(
        &[ROOT.to_owned()],
        OPTIONS,
        &CancelToken::new(),
        &mut |_| {},
    );

    assert_eq!((summary.read, summary.unsaved_folders), (1, 0));
    assert!(fixture.shard().expect("stored").needs_update());
}

const SUB: &str = r"D:\Lib\sub";

/// The root is a library folder; it and `sub` are indexed.
fn library_with_sub(label: &str) -> Fixture {
    let fixture = Fixture::new(label);
    fixture.store.add_root(ROOT).expect("root");
    fixture.add("a.jpg", b"a");
    fixture.add(r"sub\c.jpg", b"c");
    fixture.scan();
    assert!(fixture.indexed(SUB));
    fixture
}

impl Fixture {
    fn indexed(&self, folder: &str) -> bool {
        self.store.read_shard(folder).expect("shard").is_some()
    }

    /// Deletes the folder `relative` with the one file `name` in it.
    fn remove_folder(&self, relative: &str, name: &str) {
        let folder = PathBuf::from(ROOT).join(relative);
        self.disk.delete(&folder.join(name)).expect("delete");
        assert!(self.disk.try_delete_empty_directory(&folder));
    }

    fn write_empty_index(&self, folder: &str) {
        let shard = Shard {
            folder: folder.to_owned(),
            ..Shard::default()
        };
        self.store.write_shard(&shard).expect("write");
    }
}

#[test]
fn a_complete_scan_removes_the_index_of_a_folder_that_is_gone() {
    let fixture = library_with_sub("clean-gone");
    fixture.remove_folder("sub", "c.jpg");

    fixture.scan();

    assert!(!fixture.indexed(SUB));
    assert!(fixture.indexed(ROOT));
}

#[test]
fn an_offline_root_keeps_every_index() {
    let fixture = library_with_sub("clean-offline");

    fixture
        .scanner_over(Arc::new(FakeFileSystem::new()), Arc::new(FakeGate::default()))
        .scan(&[ROOT.to_owned()], OPTIONS, &CancelToken::new(), &mut |_| {});

    assert!(fixture.indexed(ROOT));
    assert!(fixture.indexed(SUB));
}

#[test]
fn a_listing_that_is_refused_or_breaks_off_keeps_the_index_of_a_gone_folder() {
    let fixture = library_with_sub("clean-incomplete");
    fixture.add(r"locked\d.jpg", b"d");
    fixture.remove_folder("sub", "c.jpg");
    let locked = PathBuf::from(ROOT).join("locked");

    fixture
        .disk
        .fail(FsOp::EnumerateFiles, &locked, io::ErrorKind::PermissionDenied);
    assert_eq!(fixture.scan().unreadable_folders, 1);
    assert!(fixture.indexed(SUB));

    fixture.disk.clear_faults();
    let broken = Arc::new(BrokenListing(fixture.disk.clone()));
    fixture.scanner_over(broken, Arc::new(FakeGate::default())).scan(
        &[ROOT.to_owned()],
        OPTIONS,
        &CancelToken::new(),
        &mut |_| {},
    );
    assert!(fixture.indexed(SUB));

    fixture.scan();
    assert!(!fixture.indexed(SUB));
}

#[test]
fn an_index_that_cannot_be_written_keeps_the_one_of_a_gone_folder() {
    let fixture = library_with_sub("clean-unsaved");
    fixture.add(r"moved\c.jpg", b"c");
    fixture.remove_folder("sub", "c.jpg");
    // A folder where the index of `moved` goes.
    let index = fixture
        ._temp
        .join("library-index")
        .join(shard_file_name(r"D:\Lib\moved"));
    std::fs::create_dir(&index).expect("block the index");

    assert_eq!(fixture.scan().unsaved_folders, 1);
    assert!(fixture.indexed(SUB), "the photo of `moved` is only here");

    std::fs::remove_dir(&index).expect("unblock");
    fixture.scan();
    assert!(!fixture.indexed(SUB));
    assert!(fixture.indexed(r"D:\Lib\moved"));
}

#[test]
fn a_folder_that_a_rule_leaves_out_keeps_its_index() {
    let fixture = library_with_sub("clean-hidden");
    fixture.disk.set_hidden(SUB);

    assert_eq!(fixture.scan().skipped_folders, 1);

    assert!(fixture.indexed(SUB));
}

#[test]
fn a_library_folder_inside_the_scanned_one_keeps_its_indexes_while_it_is_not_there() {
    let inner = r"D:\Lib\inner";
    let deep = r"D:\Lib\inner\deep";
    let fixture = Fixture::new("clean-nested");
    fixture.store.add_root(ROOT).expect("root");
    fixture.store.add_root(inner).expect("root");
    fixture.add(r"inner\c.jpg", b"c");
    fixture.add(r"inner\deep\d.jpg", b"d");
    fixture.scan();
    fixture.remove_folder(r"inner\deep", "d.jpg");
    fixture.remove_folder("inner", "c.jpg");

    fixture.scan();

    assert!(fixture.indexed(inner) && fixture.indexed(deep));

    fixture.store.remove_root(inner).expect("remove");
    fixture.scan();

    assert!(!fixture.indexed(inner) && !fixture.indexed(deep));
}

#[test]
fn a_folder_renamed_only_by_letter_case_keeps_its_index() {
    let fixture = library_with_sub("clean-case");
    fixture.remove_folder("sub", "c.jpg");
    fixture.add(r"Sub\c.jpg", b"c");

    fixture.scan();

    assert!(fixture.indexed(r"D:\Lib\Sub"));
    assert_eq!(fixture.store.shard_files().expect("files").len(), 2);
}

#[test]
fn an_index_outside_every_library_folder_is_removed_unless_the_scan_was_stopped() {
    let other = r"D:\Elsewhere";
    let fixture = Fixture::new("clean-outside");
    fixture.add("a.jpg", b"a");
    fixture.write_empty_index(other);
    // Without a library folder nothing says what is outside.
    fixture.scan();
    assert!(fixture.indexed(other));

    fixture.store.add_root(ROOT).expect("root");
    let stopped = CancelToken::new();
    stopped.cancel();
    fixture.scan_with(OPTIONS, &stopped);
    assert!(fixture.indexed(other));

    fixture.scan();
    assert!(!fixture.indexed(other));
    assert!(fixture.indexed(ROOT));
}

#[test]
fn an_index_that_another_window_writes_before_it_is_removed_stays() {
    let fixture = library_with_sub("clean-meanwhile");
    fixture.remove_folder("sub", "c.jpg");
    let (disk, store) = (fixture.disk.clone(), Arc::clone(&fixture.store));
    let job: BackgroundJob = Box::new(move || {
        disk.add_file(PathBuf::from(SUB).join("new.jpg"), b"new");
        let shard = Shard {
            folder: SUB.to_owned(),
            ..Shard::default()
        };
        store.write_shard(&shard).expect("write");
    });
    let meanwhile = Arc::new(Meanwhile {
        disk: fixture.disk.clone(),
        folder: PathBuf::from(SUB),
        job: Mutex::new(Some(job)),
    });

    fixture.scanner_over(meanwhile, Arc::new(FakeGate::default())).scan(
        &[ROOT.to_owned()],
        OPTIONS,
        &CancelToken::new(),
        &mut |_| {},
    );

    assert!(fixture.indexed(SUB));
}

#[test]
fn a_video_is_neither_listed_nor_read_by_the_folder_index() {
    let fixture = Fixture::new("scan-video");
    fixture.add("a.jpg", b"a");
    fixture.add("clip.mp4", b"v");

    let summary = fixture.scan();

    assert_eq!((summary.photos, summary.read), (1, 1));
    assert_eq!(fixture.source.take(), ["a.jpg"]);
    assert_eq!(fixture.stored(), named(&[("a.jpg", false)]));
}
