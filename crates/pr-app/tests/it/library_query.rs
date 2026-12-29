//! Rust-only: `pr_app::coordinators::library_query` (saved filters over the folder index). No C# twin. The photo
//! folders are a fake file system, the library files a `TempRoot`; no test waits for time or for a thread.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::library_query::{
    FoundPhoto, LibraryQueryError, LibraryQueryRequest, LibraryQueryResult, LibraryQueryRunner, MAX_RESULTS,
};
use pr_app::coordinators::library_scan::{LibraryScanner, ScanOptions};
use pr_app::coordinators::metadata_index::{CheckedMetadataSource, MetadataIndex, MetadataSource, Needs, PreloadGate};
use pr_app::coordinators::zoom_detail::{BackgroundJob, BackgroundRunner};
use pr_core::abstractions::FileSystem;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::{EditStore, Fingerprint};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::index::{
    FolderListing, LibraryStore, ListedPhoto, SettingsMarks, Shard, Staleness, diff, is_within, shard_file_name,
};
use pr_core::library::meta::{CaptureDay, ExifMeta, Loaded, PhotoMeta, Stars, TextSearch, XmpMeta};
use pr_core::library::query::{MatchMode, PhotoKind, Query, RatingRule, Rule};
use pr_core::metadata::{LabelNames, Rating, XmpChange};
use pr_core::model::RawPairMode;
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_test_support::{FakeClock, FakeFileSystem, FsOp, RecordingLog, TempRoot};

const ROOT: &str = r"D:\Lib";
const OPTIONS: ScanOptions = ScanOptions {
    raw_enabled: true,
    webp_heic_enabled: false,
    jpeg_xmp: false,
};

type Hook = Box<dyn FnMut() + Send>;

/// Every photo has ISO 100 and three stars, unless `ratings` says otherwise.
#[derive(Default)]
struct FakeSource {
    /// The file names whose EXIF was asked for.
    reads: Mutex<Vec<String>>,
    ratings: Mutex<HashMap<String, u8>>,
    failing: Mutex<HashSet<String>>,
    /// The sidecar each XMP read was given.
    sidecars: Mutex<Vec<(String, Option<PathBuf>)>>,
    on_read: Mutex<Option<Hook>>,
}

impl FakeSource {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.reads.lock().expect("reads"))
    }

    fn take_sidecars(&self) -> Vec<(String, Option<PathBuf>)> {
        std::mem::take(&mut self.sidecars.lock().expect("sidecars"))
    }

    fn rate(&self, name: &str, stars: u8) {
        self.ratings.lock().expect("ratings").insert(name.to_owned(), stars);
    }

    fn fail(&self, name: &str) {
        self.failing.lock().expect("failing").insert(name.to_owned());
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
        self.reads.lock().expect("reads").push(file_name(photo));
        if let Some(hook) = self.on_read.lock().expect("hook").as_mut() {
            hook();
        }
        Ok(Some(ExifMeta {
            iso: Some(100),
            ..ExifMeta::default()
        }))
    }

    fn try_xmp(
        &self,
        photo: &str,
        sidecar: Option<&Path>,
        _names: &LabelNames,
        _embedded: bool,
    ) -> io::Result<XmpMeta> {
        let name = file_name(photo);
        self.sidecars
            .lock()
            .expect("sidecars")
            .push((name.clone(), sidecar.map(Path::to_path_buf)));
        if self.failing.lock().expect("failing").contains(&name) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        let stars = self.ratings.lock().expect("ratings").get(&name).copied().unwrap_or(3);
        Ok(XmpMeta {
            rating: Stars::from_value(i64::from(stars)),
            ..XmpMeta::default()
        })
    }
}

struct IdleGate;

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

struct Fixture {
    temp: TempRoot,
    disk: Arc<FakeFileSystem>,
    source: Arc<FakeSource>,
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
        store.add_root(ROOT).expect("root");
        Self {
            temp,
            disk: Arc::new(FakeFileSystem::new()),
            source: Arc::new(FakeSource::default()),
            store,
        }
    }

    fn add(&self, relative: &str, data: &[u8]) {
        self.disk.add_file(PathBuf::from(ROOT).join(relative), data);
    }

    fn delete(&self, relative: &str) {
        self.disk.delete(&PathBuf::from(ROOT).join(relative)).expect("delete");
    }

    /// Indexes what is on the disk now and forgets the reads of doing so.
    fn scan(&self) {
        self.scan_roots(&[ROOT]);
    }

    fn scan_roots(&self, roots: &[&str]) {
        let scanner = LibraryScanner::new(
            self.disk.clone(),
            self.source.clone(),
            Arc::new(IdleGate),
            Arc::clone(&self.store),
            Arc::new(FakeClock::new()),
            Arc::new(RecordingLog::new()),
        );
        let roots: Vec<String> = roots.iter().map(|root| (*root).to_owned()).collect();
        scanner.scan(&roots, OPTIONS, &CancelToken::new(), &mut |_| {});
        self.source.take();
        self.source.take_sidecars();
    }

    fn runner(&self) -> LibraryQueryRunner {
        let files = Arc::new(PhysicalFileSystem);
        LibraryQueryRunner::new(
            self.disk.clone(),
            self.source.clone(),
            Arc::new(IdleGate),
            Arc::clone(&self.store),
            Arc::new(EditStore::new(files.clone(), self.temp.join("edits.json"))),
            Arc::new(CollectionStore::new(files, self.temp.join("collections.json"))),
            Arc::new(RecordingLog::new()),
        )
    }

    fn run(&self, request: &LibraryQueryRequest) -> LibraryQueryResult {
        self.runner().run(request, &CancelToken::new()).expect("query")
    }
}

fn request(rules: Vec<Rule>) -> LibraryQueryRequest {
    LibraryQueryRequest {
        query: Query {
            match_mode: MatchMode::All,
            rules,
        },
        folders: None,
        options: OPTIONS,
        pair_mode: RawPairMode::PreferJpeg,
        today: CaptureDay::of(DateTimeUtc::MIN),
    }
}

fn three_stars() -> LibraryQueryRequest {
    request(vec![Rule::Rating(RatingRule::AtLeast(Stars::from_value(3)))])
}

/// The file names of each hit, the one that stands for it first.
fn names(photos: &[FoundPhoto]) -> Vec<Vec<String>> {
    photos
        .iter()
        .map(|photo| photo.files().map(|file| file_name(&file.path)).collect())
        .collect()
}

fn hits(expected: &[&[&str]]) -> Vec<Vec<String>> {
    expected
        .iter()
        .map(|photo| photo.iter().map(|name| (*name).to_owned()).collect())
        .collect()
}

#[test]
fn pairs_are_whole_also_when_a_half_appeared_or_went_after_the_scan() {
    let fixture = Fixture::new("query-pairs");
    for name in ["a.jpg", "a.cr2", "b.jpg"] {
        fixture.add(name, b"x");
    }
    fixture.scan();

    assert_eq!(
        names(&fixture.run(&three_stars()).photos),
        hits(&[&["a.jpg", "a.cr2"], &["b.jpg"]])
    );
    assert!(fixture.source.take().is_empty(), "unchanged photos are not read");
    // Only the two files together have both.
    let both = request(vec![Rule::Kind(PhotoKind::Raw), Rule::NameContains(".jpg".to_owned())]);
    assert_eq!(names(&fixture.run(&both).photos), hits(&[&["a.jpg", "a.cr2"]]));

    let separate = LibraryQueryRequest {
        pair_mode: RawPairMode::Separate,
        ..three_stars()
    };
    assert_eq!(
        names(&fixture.run(&separate).photos),
        hits(&[&["a.cr2"], &["a.jpg"], &["b.jpg"]])
    );

    fixture.add("b.cr2", b"new");
    assert_eq!(
        names(&fixture.run(&three_stars()).photos),
        hits(&[&["a.jpg", "a.cr2"], &["b.jpg", "b.cr2"]])
    );
    assert_eq!(fixture.source.take(), ["b.cr2"]);

    fixture.delete("a.cr2");
    let result = fixture.run(&three_stars());
    assert_eq!(names(&result.photos), hits(&[&["a.jpg"], &["b.jpg", "b.cr2"]]));
    assert_eq!(result.missing, 0, "the photo is still there");
}

#[test]
fn a_changed_photo_is_read_and_judged_again_and_a_gone_one_is_dropped() {
    let fixture = Fixture::new("query-stale");
    for name in ["a.jpg", "b.jpg", "c.jpg", "d.jpg"] {
        fixture.add(name, b"x");
    }
    fixture.scan();
    fixture.source.rate("a.jpg", 1);
    fixture.add("a.jpg", b"changed");
    fixture.delete("c.jpg");
    fixture.add("d.jpg", b"changed");
    fixture.source.fail("d.jpg");

    let result = fixture.run(&three_stars());
    assert_eq!(names(&result.photos), hits(&[&["b.jpg"]]));
    assert_eq!((result.missing, result.not_read, result.offline), (1, 1, 0));
    assert_eq!(fixture.source.take(), ["a.jpg", "d.jpg"]);
}

#[test]
fn an_unread_photo_is_counted_and_never_a_hit() {
    let fixture = Fixture::new("query-pending");
    fixture.add("a.jpg", b"a");
    fixture.add("b.jpg", b"b");
    fixture.source.fail("b.jpg");
    fixture.scan();

    // The name alone would decide it.
    let by_name = request(vec![Rule::NameContains(".jpg".to_owned())]);
    let result = fixture.run(&by_name);
    assert_eq!(names(&result.photos), hits(&[&["a.jpg"]]));
    assert_eq!(result.not_read, 1);
    assert_eq!(
        fixture
            .run(&request(vec![Rule::NameContains("zz".to_owned())]))
            .not_read,
        0
    );

    // Values read with the other JPEG setting are not the current ones.
    let embedded = LibraryQueryRequest {
        options: ScanOptions {
            jpeg_xmp: true,
            ..OPTIONS
        },
        ..three_stars()
    };
    let result = fixture.run(&embedded);
    assert!(result.photos.is_empty());
    assert_eq!(result.not_read, 2);
    assert!(fixture.source.take().is_empty());
}

#[test]
fn a_text_search_counts_photos_of_an_older_index_until_their_folder_is_updated() {
    let fixture = Fixture::new("query-texts");
    fixture.add("a.jpg", b"a");
    fixture.scan();
    // The index as a version before stored texts left it.
    let files = fixture.store.shard_files().expect("shards");
    let text = std::fs::read_to_string(&files[0]).expect("shard");
    assert!(text.contains(r#","tx":{}"#), "{text}");
    std::fs::write(&files[0], text.replace(r#","tx":{}"#, "")).expect("write");

    let by_title = request(vec![Rule::Text(TextSearch::Title, "sea".to_owned())]);
    let result = fixture.run(&by_title);
    assert!(result.photos.is_empty());
    assert_eq!((result.without_texts, result.undecided, result.not_read), (1, 0, 0));
    // Other conditions answer as before and read nothing.
    assert_eq!(fixture.run(&three_stars()).photos.len(), 1);
    assert!(fixture.source.take().is_empty());

    fixture.scan();
    let result = fixture.run(&by_title);
    assert_eq!(result.without_texts, 0);
}

#[test]
fn a_search_that_uses_an_unreadable_store_does_not_run() {
    let fixture = Fixture::new("query-damaged");
    fixture.add("a.jpg", b"a");
    fixture.scan();
    std::fs::write(fixture.temp.join("edits.json"), "not json").expect("write");
    std::fs::write(fixture.temp.join("collections.json"), "not json").expect("write");
    let run = |rule: Rule| fixture.runner().run(&request(vec![rule]), &CancelToken::new());

    assert!(matches!(run(Rule::Edited(false)), Err(LibraryQueryError::Edits(_))));
    assert!(matches!(
        run(Rule::Collection("Quick Collection".to_owned())),
        Err(LibraryQueryError::Collections(_))
    ));
    assert_eq!(fixture.run(&three_stars()).photos.len(), 1);
}

#[test]
fn a_stopped_search_reads_no_further_photo() {
    let fixture = Fixture::new("query-cancel");
    fixture.add("a.jpg", b"a");
    fixture.add("b.jpg", b"b");
    fixture.scan();
    let before = CancelToken::new();
    before.cancel();
    assert!(matches!(
        fixture.runner().run(&three_stars(), &before),
        Err(LibraryQueryError::Canceled)
    ));

    fixture.add("a.jpg", b"changed");
    fixture.add("b.jpg", b"changed");
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    *fixture.source.on_read.lock().expect("hook") = Some(Box::new(move || stop.cancel()));
    assert!(matches!(
        fixture.runner().run(&three_stars(), &cancel),
        Err(LibraryQueryError::Canceled)
    ));
    assert_eq!(fixture.source.take(), ["a.jpg"]);
}

/// An index of `count` read photos of `folder`, none of which is on the disk.
fn index_of(fixture: &Fixture, folder: &str, count: usize) {
    let listing = FolderListing {
        photos: (0..count)
            .map(|number| ListedPhoto {
                name: format!("p{number:05}.jpg"),
                stamps: None,
            })
            .collect(),
        interrupted: false,
    };
    let mut photos = diff(None, &listing, SettingsMarks::default()).records;
    let xmp = XmpMeta {
        rating: Stars::from_value(3),
        ..XmpMeta::default()
    };
    for record in &mut photos {
        record.set_read(None, &xmp);
    }
    let shard = Shard {
        folder: folder.to_owned(),
        marks: SettingsMarks::default(),
        stale: Staleness::default(),
        changes: 0,
        photos,
    };
    fixture.store.write_shard(&shard).expect("shard");
}

#[test]
fn more_hits_than_the_limit_ask_for_a_narrower_search() {
    let fixture = Fixture::new("query-limit");
    fixture.disk.add_dir(ROOT);
    index_of(&fixture, ROOT, MAX_RESULTS);
    let result = fixture.run(&three_stars());
    assert_eq!((result.missing, result.photos.len()), (MAX_RESULTS, 0));

    index_of(&fixture, ROOT, MAX_RESULTS + 1);
    assert!(matches!(
        fixture.runner().run(&three_stars(), &CancelToken::new()),
        Err(LibraryQueryError::TooManyResults)
    ));
}

#[test]
fn hits_under_a_root_that_is_not_there_do_not_count_against_the_limit() {
    let fixture = Fixture::new("query-offline");
    fixture.store.add_root(r"E:\On").expect("root");
    fixture.disk.add_file(r"E:\On\a.jpg", b"a");
    fixture.scan_roots(&[r"E:\On"]);
    index_of(&fixture, ROOT, MAX_RESULTS + 1);

    let result = fixture.run(&three_stars());

    assert_eq!(names(&result.photos), hits(&[&["a.jpg"]]));
    assert_eq!((result.offline, result.missing), (MAX_RESULTS + 1, 0));
}

#[test]
fn hits_in_a_folder_that_went_do_not_count_against_the_limit() {
    let fixture = Fixture::new("query-renamed");
    fixture.add("a.jpg", b"a");
    fixture.scan();
    index_of(&fixture, r"D:\Lib\old", MAX_RESULTS + 1);

    let result = fixture.run(&three_stars());

    assert_eq!(names(&result.photos), hits(&[&["a.jpg"]]));
    assert_eq!((result.missing, result.offline), (MAX_RESULTS + 1, 0));
}

fn paths(result: &LibraryQueryResult) -> Vec<&str> {
    result.photos.iter().map(|photo| photo.file.path.as_str()).collect()
}

#[test]
fn a_folder_indexed_under_two_paths_is_searched_once_under_its_real_one() {
    // The two links put their index file after and before the one of `D:\Trip`.
    for link in ["fav", "pick"] {
        let folder = format!(r"{ROOT}\{link}");
        assert_eq!(shard_file_name(&folder) < shard_file_name(r"D:\Trip"), link == "pick");
        let fixture = Fixture::new("query-junction");
        // The link is a junction to `D:\Trip`.
        fixture.add(&format!(r"{link}\a.jpg"), b"a");
        fixture.disk.set_real_path(&folder, r"D:\Trip");
        fixture.scan();
        assert_eq!(fixture.run(&three_stars()).photos.len(), 1, "the link alone");

        fixture.disk.add_file(r"D:\Trip\a.jpg", b"a");
        fixture.store.add_root(r"D:\Trip").expect("root");
        fixture.scan_roots(&[ROOT, r"D:\Trip"]);

        assert_eq!(paths(&fixture.run(&three_stars())), [r"D:\Trip\a.jpg"]);
    }
}

#[test]
fn a_new_hit_is_found_when_the_scan_reaches_its_folder_through_a_link_first() {
    let fixture = Fixture::new("query-stale-real");
    fixture.add(r"z\Trip\a.jpg", b"a");
    fixture.scan();
    // `a_link` is a junction to `z\Trip` and is walked before it from now on.
    fixture.disk.set_real_path(r"D:\Lib\a_link", r"D:\Lib\z\Trip");
    for folder in [r"a_link", r"z\Trip"] {
        fixture.add(&format!(r"{folder}\a.jpg"), b"a");
        fixture.add(&format!(r"{folder}\new.jpg"), b"new");
    }
    fixture.scan();
    let stale = fixture
        .store
        .read_shard(r"D:\Lib\z\Trip")
        .expect("read")
        .expect("shard");
    assert_eq!(stale.photos.len(), 1, "the real path is not scanned again");

    let result = fixture.run(&three_stars());

    assert_eq!(paths(&result), [r"D:\Lib\z\Trip\a.jpg", r"D:\Lib\z\Trip\new.jpg"]);
    assert_eq!(result.missing, 0);
}

#[test]
fn hits_that_two_indexes_of_one_folder_hold_count_once() {
    let fixture = Fixture::new("query-twice");
    fixture.disk.add_dir(r"D:\Lib\one");
    fixture.disk.add_dir(r"D:\Lib\two");
    fixture.disk.set_real_path(r"D:\Lib\two", r"D:\Lib\one");
    index_of(&fixture, r"D:\Lib\one", MAX_RESULTS);
    index_of(&fixture, r"D:\Lib\two", MAX_RESULTS);

    let result = fixture.run(&three_stars());

    assert_eq!((result.missing, result.photos.len()), (MAX_RESULTS, 0));
}

#[test]
fn what_cannot_be_searched_is_counted() {
    let fixture = Fixture::new("query-counted");
    fixture.add("a.jpg", b"a");
    fixture.add(r"gone\b.jpg", b"b");
    fixture.add(r"locked\c.jpg", b"c");
    fixture.add(r"newer\d.jpg", b"d");
    fixture.scan();
    fixture.delete(r"gone\b.jpg");
    assert!(fixture.disk.try_delete_empty_directory(Path::new(r"D:\Lib\gone")));
    fixture
        .disk
        .fail(FsOp::EnumerateFiles, r"D:\Lib\locked", io::ErrorKind::PermissionDenied);
    let shard = fixture
        .temp
        .join("library-index")
        .join(shard_file_name(r"D:\Lib\newer"));
    let text = std::fs::read_to_string(&shard).expect("shard");
    assert!(text.contains(r#""version":1"#));
    std::fs::write(&shard, text.replace(r#""version":1"#, r#""version":2"#)).expect("shard");

    let result = fixture.run(&three_stars());

    assert_eq!(names(&result.photos), hits(&[&["a.jpg"]]));
    assert_eq!(
        (
            result.missing,
            result.offline,
            result.unreadable_folders,
            result.unreadable_indexes
        ),
        (1, 0, 1, 1)
    );
}

#[test]
fn edit_and_collection_rules_are_asked_with_what_is_stored() {
    let fixture = Fixture::new("query-stores");
    for name in ["a.jpg", "a.cr2", "b.jpg"] {
        fixture.add(name, b"x");
    }
    fixture.scan();
    let found = |rule: Rule| fixture.run(&request(vec![rule]));
    let all = hits(&[&["a.jpg", "a.cr2"], &["b.jpg"]]);
    assert_eq!(names(&found(Rule::Edited(false)).photos), all);

    let files = Arc::new(PhysicalFileSystem);
    CollectionStore::new(files.clone(), fixture.temp.join("collections.json"))
        .add("Quick Collection", &[r"D:\Lib\a.cr2".to_owned()])
        .expect("collection");
    assert_eq!(
        names(&found(Rule::Collection("Quick Collection".to_owned())).photos),
        hits(&[&["a.jpg", "a.cr2"]])
    );

    let edits = EditStore::new(files, fixture.temp.join("edits.json"));
    let print = |length| Fingerprint { hash: [0; 32], length };
    let brighter = EditRecipe {
        exposure: 50,
        ..EditRecipe::default()
    };
    edits.save(r"D:\Lib\a.jpg", print(1), &brighter).expect("edit");
    assert_eq!(names(&found(Rule::Edited(true)).photos), hits(&[&["a.jpg", "a.cr2"]]));
    assert_eq!(names(&found(Rule::Edited(false)).photos), hits(&[&["b.jpg"]]));

    // Another picture at the path: whether this one is edited cannot be told.
    edits
        .save(r"D:\Lib\a.jpg", print(2), &EditRecipe::default())
        .expect("edit");
    let result = found(Rule::Edited(false));
    assert_eq!(names(&result.photos), hits(&[&["b.jpg"]]));
    assert_eq!(result.undecided, 1);
}

#[test]
fn a_new_or_changed_sidecar_is_read_with_its_photo() {
    let fixture = Fixture::new("query-sidecar");
    fixture.add("a.cr2", b"a");
    fixture.scan();
    let read = [("a.cr2".to_owned(), Some(PathBuf::from(ROOT).join("a.xmp")))];

    for content in [&b"x"[..], b"changed"] {
        fixture.add("a.xmp", content);
        assert_eq!(fixture.run(&three_stars()).photos.len(), 1);
        assert_eq!(fixture.source.take_sidecars(), read);
        fixture.scan();
    }
}

#[test]
fn only_wanted_folders_under_a_root_are_searched() {
    assert!(is_within("d:/lib/Sub", r"D:\Lib\"));
    assert!(is_within(r"D:\Lib", r"D:\"));
    assert!(!is_within(r"D:\Lib2", ROOT));
    assert!(!is_within(ROOT, ""));

    let fixture = Fixture::new("query-folders");
    fixture.add("a.jpg", b"a");
    fixture.add(r"sub\c.jpg", b"c");
    fixture.scan();
    // A copy of an index file under another name is not a second folder.
    let index = fixture.temp.join("library-index");
    std::fs::copy(index.join(shard_file_name(ROOT)), index.join("0000000000000000.json")).expect("copy");

    let within = |folder: &str| LibraryQueryRequest {
        folders: Some(vec![folder.to_owned()]),
        ..three_stars()
    };
    assert_eq!(
        names(&fixture.run(&three_stars()).photos),
        hits(&[&["a.jpg"], &["c.jpg"]])
    );
    assert_eq!(names(&fixture.run(&within(r"d:\lib\SUB")).photos), hits(&[&["c.jpg"]]));
    assert!(fixture.run(&within(r"E:\Other")).photos.is_empty());

    fixture.store.remove_root(ROOT).expect("remove");
    assert!(fixture.run(&three_stars()).photos.is_empty());
}

struct NoReads;

impl MetadataSource for NoReads {
    fn exif(&self, photo: &str) -> Option<ExifMeta> {
        panic!("EXIF of {photo} read again");
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        panic!("XMP of {photo} read again");
    }
}

#[derive(Default)]
struct CountingRunner(AtomicUsize);

impl BackgroundRunner for CountingRunner {
    fn run(&self, _name: &'static str, _job: BackgroundJob) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn the_metadata_index_filled_from_a_result_reads_nothing() {
    let fixture = Fixture::new("query-fill");
    fixture.add("a.jpg", b"a");
    fixture.add("a.cr2", b"a");
    fixture.scan();
    let result = fixture.run(&three_stars());
    let runner = Arc::new(CountingRunner::default());
    let mut index = MetadataIndex::new(Arc::new(NoReads), Arc::new(IdleGate), runner.clone(), |_| {});

    index.fill(
        index.write_mark(),
        result.names.clone(),
        result
            .photos
            .iter()
            .flat_map(FoundPhoto::files)
            .map(|file| (file.path.as_str(), &file.meta)),
    );
    let paths: Vec<&str> = result
        .photos
        .iter()
        .flat_map(FoundPhoto::files)
        .map(|file| file.path.as_str())
        .collect();
    index.request(paths.iter().copied(), Needs { exif: true, xmp: true });

    assert_eq!(runner.0.load(Ordering::SeqCst), 0);
    assert_eq!(index.pending_count(), 0);
    for path in paths {
        let meta = index.meta(path);
        assert_eq!(meta.xmp.ready().map(|xmp| xmp.rating.value()), Some(3));
        assert_eq!(
            meta.exif
                .ready()
                .and_then(|exif| exif.as_ref())
                .and_then(|exif| exif.iso),
            Some(100)
        );
    }
}

fn read_values(stars: u8) -> PhotoMeta {
    PhotoMeta {
        exif: Loaded::Ready(None),
        xmp: Loaded::Ready(XmpMeta {
            rating: Stars::from_value(i64::from(stars)),
            ..XmpMeta::default()
        }),
    }
}

fn stars_of(index: &MetadataIndex, photo: &str) -> Option<u8> {
    index.meta(photo).xmp.ready().map(|xmp| xmp.rating.value())
}

#[test]
fn filling_takes_no_sidecar_value_that_a_later_write_made_old() {
    let mut index = MetadataIndex::new(
        Arc::new(NoReads),
        Arc::new(IdleGate),
        Arc::new(CountingRunner::default()),
        |_| {},
    );
    let rated = XmpChange::Rating(Rating::new(5).expect("rating"));
    let mark = index.write_mark();
    // Written while the other reader ran, and the view of its result starts after that.
    index.note_change(r"D:\Lib\a.jpg", &rated);
    index.settle_change(r"D:\Lib\a.jpg", &rated);
    index.forget_change(r"D:\Lib\b.jpg", &rated);
    index.reset();
    let old = read_values(1);
    let photos = [r"D:\Lib\a.jpg", r"D:\Lib\b.jpg", r"D:\Lib\c.jpg"];
    index.fill(mark, LabelNames::default(), photos.map(|photo| (photo, &old)));

    assert_eq!(photos.map(|photo| stars_of(&index, photo)), [None, None, Some(1)]);
    assert!(index.meta(photos[0]).exif.ready().is_some());

    // A value that is known stays; a reader that started after the writes is believed.
    let new = read_values(2);
    index.fill(
        index.write_mark(),
        LabelNames::default(),
        photos.map(|photo| (photo, &new)),
    );
    assert_eq!(photos.map(|photo| stars_of(&index, photo)), [Some(2), Some(2), Some(1)]);
}

#[test]
fn a_write_that_ends_after_the_mark_counts_as_later() {
    let mut index = MetadataIndex::new(
        Arc::new(NoReads),
        Arc::new(IdleGate),
        Arc::new(CountingRunner::default()),
        |_| {},
    );
    let rated = XmpChange::Rating(Rating::new(5).expect("rating"));
    index.note_change(r"D:\Lib\a.jpg", &rated);
    let mark = index.write_mark();
    index.settle_change(r"D:\Lib\a.jpg", &rated);
    index.reset();
    let old = read_values(1);
    index.fill(mark, LabelNames::default(), [(r"D:\Lib\a.jpg", &old)]);

    assert_eq!(stars_of(&index, r"D:\Lib\a.jpg"), None);
}
