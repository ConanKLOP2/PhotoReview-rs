//! The index of the library folders: the scan plan (pure) and its two kinds of file under a `TempRoot`. Rust-only, no
//! C# counterpart.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use pr_core::abstractions::FileStat;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::index::{
    FolderListing, LibraryStore, ListedPhoto, MAX_PHOTOS_PER_FOLDER, PhotoRecord, PhotoStamps, ScanPlan, SettingsMarks,
    Shard, Staleness, diff, shard_file_name,
};
use pr_core::library::json_store::{JsonStore, StoreError};
use pr_core::library::meta::{ExifMeta, FlagValue, Loaded, PhotoMeta, SearchTexts, Stars, Texts, XmpMeta};
use pr_core::metadata::TextField;
use pr_core::time::DateTimeUtc;
use pr_test_support::{LogLevel, RecordingLog, TempRoot};

const FOLDER: &str = r"D:\Photos";
const OFF: SettingsMarks = SettingsMarks { jpeg_xmp: false };
const ON: SettingsMarks = SettingsMarks { jpeg_xmp: true };

fn stat(length: u64, ticks: i64) -> FileStat {
    FileStat {
        length,
        last_write_utc: DateTimeUtc::from_ticks(ticks).expect("ticks"),
    }
}

fn photo(name: &str, length: u64, ticks: i64) -> ListedPhoto {
    ListedPhoto {
        name: name.to_owned(),
        stamps: Some(PhotoStamps {
            file: stat(length, ticks),
            sidecar: None,
        }),
    }
}

fn with_sidecar(mut listed: ListedPhoto, sidecar: Option<FileStat>) -> ListedPhoto {
    if let Some(stamps) = listed.stamps.as_mut() {
        stamps.sidecar = sidecar;
    }
    listed
}

fn complete(photos: Vec<ListedPhoto>) -> FolderListing {
    FolderListing {
        photos,
        interrupted: false,
    }
}

fn interrupted(photos: Vec<ListedPhoto>) -> FolderListing {
    FolderListing {
        photos,
        interrupted: true,
    }
}

fn exif() -> ExifMeta {
    ExifMeta {
        camera: Some("Camera One".to_owned()),
        lens: Some("Lens 50".to_owned()),
        iso: Some(400),
        captured: DateTimeUtc::from_ticks(638_000_000_000_000_000),
    }
}

fn xmp() -> XmpMeta {
    XmpMeta {
        rating: Stars::from_value(5),
        flag: FlagValue::Pick,
        label: Some("Red".to_owned()),
        keywords: vec!["Sea".to_owned(), "Port".to_owned()].into(),
        texts: words("Harbour", "Boats at dawn", &["Ann", "Bo"]),
    }
}

fn words(title: &str, caption: &str, creators: &[&str]) -> Texts {
    let mut texts = SearchTexts::default();
    texts.set(TextField::Title, &[title.to_owned()]);
    texts.set(TextField::Caption, &[caption.to_owned()]);
    let creators: Vec<String> = creators.iter().map(|name| (*name).to_owned()).collect();
    texts.set(TextField::Creator, &creators);
    Texts::from(texts)
}

/// The index after a scan of `photos` in which every read succeeded.
fn scanned(photos: Vec<ListedPhoto>, marks: SettingsMarks) -> Shard {
    let mut records = diff(None, &complete(photos), marks).records;
    for record in &mut records {
        record.set_read(Some(&exif()), &xmp());
    }
    Shard {
        folder: FOLDER.to_owned(),
        marks,
        stale: Staleness::default(),
        changes: 0,
        photos: records,
    }
}

fn names(plan: &ScanPlan) -> Vec<&str> {
    plan.records.iter().map(PhotoRecord::name).collect()
}

fn read_names(plan: &ScanPlan) -> Vec<&str> {
    plan.read.iter().map(|&index| plan.records[index].name()).collect()
}

fn three() -> Vec<ListedPhoto> {
    vec![photo("a.jpg", 10, 1), photo("b.jpg", 20, 2), photo("c.jpg", 30, 3)]
}

#[test]
fn diff_without_a_shard_reads_every_photo() {
    let plan = diff(None, &complete(three()), OFF);
    assert_eq!(read_names(&plan), ["a.jpg", "b.jpg", "c.jpg"]);
    assert!(plan.records.iter().all(PhotoRecord::is_unread));
    assert_eq!(plan.records[0].meta(), PhotoMeta::default());
    assert!(plan.dropped.is_empty());
    assert_eq!(plan.over_limit, 0);
}

#[test]
fn diff_keeps_unchanged_reads_changed_and_new_and_drops_gone() {
    let old = scanned(three(), OFF);
    let listing = complete(vec![
        photo("d.jpg", 30, 3),
        photo("a.jpg", 10, 1),
        photo("b.jpg", 21, 2),
    ]);
    let plan = diff(Some(&old), &listing, OFF);
    assert_eq!(names(&plan), ["a.jpg", "b.jpg", "d.jpg"]);
    assert_eq!(read_names(&plan), ["b.jpg", "d.jpg"]);
    assert_eq!(plan.dropped, ["c.jpg"]);
    assert_eq!(plan.records[0], old.photos[0]);
    // No value of the old file survives on a changed one.
    assert_eq!(plan.records[1].meta(), PhotoMeta::default());
}

#[test]
fn diff_reads_again_when_only_the_time_changed() {
    let old = scanned(vec![photo("a.jpg", 10, 1)], OFF);
    let plan = diff(Some(&old), &complete(vec![photo("a.jpg", 10, 2)]), OFF);
    assert_eq!(read_names(&plan), ["a.jpg"]);
}

#[test]
fn diff_reads_again_when_only_the_sidecar_changed() {
    let bare = || photo("a.cr2", 10, 1);
    let had = scanned(vec![with_sidecar(bare(), Some(stat(100, 5)))], OFF);
    let had_none = scanned(vec![bare()], OFF);
    let cases = [
        (&had, Some(stat(101, 5))),
        (&had, Some(stat(100, 6))),
        (&had, None),
        (&had_none, Some(stat(100, 5))),
    ];
    for (old, sidecar) in cases {
        let plan = diff(Some(old), &complete(vec![with_sidecar(bare(), sidecar)]), OFF);
        assert_eq!(read_names(&plan), ["a.cr2"], "{sidecar:?}");
    }
    let same = diff(
        Some(&had),
        &complete(vec![with_sidecar(bare(), Some(stat(100, 5)))]),
        OFF,
    );
    assert!(same.read.is_empty());
}

/// A JPEG shows `<base>.xmp` only beside its RAW: losing or gaining the RAW turns the stamp to `None` or back.
#[test]
fn diff_reads_a_jpeg_again_when_it_stops_or_starts_showing_the_sidecar() {
    let jpeg = |sidecar| with_sidecar(photo("a.jpg", 20, 2), sidecar);
    let shown = Some(stat(100, 5));
    let paired = scanned(vec![photo("a.cr2", 10, 1), jpeg(shown)], OFF);
    let lost = diff(Some(&paired), &complete(vec![jpeg(None)]), OFF);
    assert_eq!(read_names(&lost), ["a.jpg"]);
    assert_eq!(lost.records[0].meta(), PhotoMeta::default());

    let lone = scanned(vec![jpeg(None)], OFF);
    let gained = diff(Some(&lone), &complete(vec![photo("a.cr2", 10, 1), jpeg(shown)]), OFF);
    assert_eq!(read_names(&gained), ["a.cr2", "a.jpg"]);
}

#[test]
fn diff_reads_unread_records_and_photos_without_stamps() {
    let mut old = scanned(vec![photo("a.jpg", 10, 1), photo("b.jpg", 20, 2)], OFF);
    old.photos[0].set_unread();
    let unknown = ListedPhoto {
        name: "b.jpg".to_owned(),
        stamps: None,
    };
    let plan = diff(Some(&old), &complete(vec![photo("a.jpg", 10, 1), unknown]), OFF);
    assert_eq!(read_names(&plan), ["a.jpg", "b.jpg"]);
    assert!(plan.dropped.is_empty());
}

#[test]
fn diff_interrupted_listing_removes_nothing() {
    let old = scanned(three(), OFF);
    let listing = interrupted(vec![photo("b.jpg", 21, 2), photo("d.jpg", 40, 4)]);
    let plan = diff(Some(&old), &listing, OFF);
    assert_eq!(names(&plan), ["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
    assert_eq!(read_names(&plan), ["b.jpg", "d.jpg"]);
    assert!(plan.dropped.is_empty());
    assert_eq!(plan.records[0], old.photos[0]);
    assert_eq!(plan.records[2], old.photos[2]);
}

#[test]
fn diff_another_setting_reads_the_jpeg_files_again() {
    let photos = || vec![photo("a.JPG", 10, 1), photo("b.cr2", 20, 2), photo("c.jpeg", 30, 3)];
    let old = scanned(photos(), OFF);
    let plan = diff(Some(&old), &complete(photos()), ON);
    assert_eq!(read_names(&plan), ["a.JPG", "c.jpeg"]);
    assert_eq!(plan.records[1], old.photos[1]);

    // A JPEG the listing did not reach must not count as read under the new setting.
    let partial = diff(Some(&old), &interrupted(Vec::new()), ON);
    assert!(partial.read.is_empty());
    let unread: Vec<bool> = partial.records.iter().map(PhotoRecord::is_unread).collect();
    assert_eq!(unread, [true, false, true]);
}

#[test]
fn diff_takes_the_listed_spelling_without_reading_again() {
    let old = scanned(vec![photo("a.jpg", 10, 1)], OFF);
    let plan = diff(Some(&old), &complete(vec![photo("A.JPG", 10, 1)]), OFF);
    assert_eq!(names(&plan), ["A.JPG"]);
    assert!(plan.read.is_empty());
    assert!(plan.dropped.is_empty());
}

#[test]
fn diff_prefers_the_record_with_the_same_spelling() {
    let old = scanned(vec![photo("a.jpg", 10, 1), photo("A.JPG", 20, 2)], OFF);
    let plan = diff(Some(&old), &complete(vec![photo("a.jpg", 10, 1)]), OFF);
    assert!(plan.read.is_empty());
    assert_eq!(plan.dropped, ["A.JPG"]);
}

#[test]
fn diff_reads_a_second_spelling_that_has_no_record() {
    let old = scanned(vec![photo("a.jpg", 10, 1)], OFF);
    let listing = complete(vec![photo("a.jpg", 10, 1), photo("A.JPG", 20, 2)]);
    let plan = diff(Some(&old), &listing, OFF);
    assert_eq!(names(&plan), ["A.JPG", "a.jpg"]);
    assert_eq!(read_names(&plan), ["A.JPG"]);
}

#[test]
fn set_unread_keeps_name_and_stamps() {
    let sidecar = Some(stat(100, 5));
    let mut record = scanned(vec![with_sidecar(photo("a.cr2", 10, 1), sidecar)], OFF)
        .photos
        .remove(0);
    record.set_unread();
    assert!(record.is_unread());
    assert_eq!(record.name(), "a.cr2");
    assert!(record.matches(&PhotoStamps {
        file: stat(10, 1),
        sidecar,
    }));
}

#[test]
fn diff_holds_at_most_the_limit_and_keeps_what_it_has() {
    assert_eq!(MAX_PHOTOS_PER_FOLDER, 50_000);
    let all: Vec<ListedPhoto> = (0..=MAX_PHOTOS_PER_FOLDER)
        .map(|index| photo(&format!("{index:05}.jpg"), 1, 1))
        .collect();
    let first = diff(None, &complete(all.clone()), OFF);
    assert_eq!(first.records.len(), 50_000);
    assert_eq!(first.over_limit, 1);
    assert_eq!(first.records.last().map(PhotoRecord::name), Some("49999.jpg"));

    // "!new.jpg" sorts before every stored name and still does not push one out.
    let old = scanned(all[..MAX_PHOTOS_PER_FOLDER].to_vec(), OFF);
    let mut more = all[..MAX_PHOTOS_PER_FOLDER].to_vec();
    more.push(photo("!new.jpg", 1, 1));
    let full = diff(Some(&old), &complete(more), OFF);
    assert_eq!((full.records.len(), full.over_limit), (50_000, 1));
    assert!(full.read.is_empty());
    assert!(full.dropped.is_empty());

    let partial = diff(Some(&old), &interrupted(vec![photo("!new.jpg", 1, 1)]), OFF);
    assert_eq!((partial.records.len(), partial.over_limit), (50_000, 1));
    assert!(partial.read.is_empty());
}

struct Fixture {
    _root: TempRoot,
    roots_file: PathBuf,
    index_dir: PathBuf,
    log: Arc<RecordingLog>,
    store: LibraryStore,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("library-index");
        let roots_file = root.path().join("library.json");
        let index_dir = root.path().join("library-index");
        let log = Arc::new(RecordingLog::new());
        let store = LibraryStore::new(
            Arc::new(PhysicalFileSystem),
            log.clone(),
            roots_file.clone(),
            index_dir.clone(),
        );
        Self {
            _root: root,
            roots_file,
            index_dir,
            log,
            store,
        }
    }

    fn shard_file(&self, folder: &str) -> PathBuf {
        self.index_dir.join(shard_file_name(folder))
    }

    fn put_shard(&self, content: &str) {
        fs::create_dir_all(&self.index_dir).expect("folder");
        fs::write(self.shard_file(FOLDER), content).expect("write");
    }
}

#[test]
fn shard_file_name_is_the_hash_of_the_folder_key() {
    assert_eq!(shard_file_name(FOLDER), "ffed387951ff3b28.json");
    assert_eq!(shard_file_name("d:/photos/"), "ffed387951ff3b28.json");
}

#[test]
fn shard_is_written_compact_and_read_back() {
    let fixture = Fixture::new();
    let mut shard = scanned(three(), ON);
    shard.photos[1].set_read(None, &XmpMeta::default());
    shard.photos[2].set_unread();
    fixture.store.write_shard(&shard).expect("write");

    let back = fixture.store.read_shard("d:/photos").expect("read").expect("shard");
    assert_eq!(back, shard);
    assert_eq!(
        back.photos[0].meta(),
        PhotoMeta {
            exif: Loaded::Ready(Some(exif())),
            xmp: Loaded::Ready(xmp()),
        }
    );
    assert_eq!(back.photos[1].meta().exif, Loaded::Ready(None));
    assert_eq!(back.photos[2].meta(), PhotoMeta::default());

    let text = fs::read_to_string(fixture.shard_file(FOLDER)).expect("shard");
    assert!(text.starts_with(r#"{"version":1,"#), "{text}");
    assert!(!text.contains('\n'));
    assert!(text.contains(r#"{"n":"c.jpg","s":30,"t":3,"u":true}"#), "{text}");
}

#[test]
fn damaged_shard_is_ignored_and_built_again() {
    for content in [
        "",
        "not json",
        "[1]",
        r#"{"folder":"D:\\Photos"}"#,
        r#"{"version":1,"folder":"D:\\Photos"}"#,
    ] {
        let fixture = Fixture::new();
        fixture.put_shard(content);
        assert_eq!(fixture.store.read_shard(FOLDER).expect("read"), None, "{content}");
        assert!(fixture.log.contains(LogLevel::Warn, "damaged"), "{content}");

        let shard = scanned(three(), OFF);
        fixture.store.write_shard(&shard).expect("write");
        assert_eq!(fixture.store.read_shard(FOLDER).expect("read"), Some(shard));
    }
}

#[test]
fn shard_larger_than_the_default_limit_is_written_and_read_back() {
    let fixture = Fixture::new();
    let mut shard = scanned(vec![photo("a.jpg", 10, 1)], OFF);
    // Above the 16 MiB a `JsonStore` allows unless told otherwise.
    shard.photos[0].set_xmp(&XmpMeta {
        label: Some("x".repeat(17 * 1024 * 1024)),
        ..xmp()
    });
    fixture.store.write_shard(&shard).expect("write");
    let back = fixture.store.read_shard(FOLDER).expect("read").expect("shard");
    // Not `assert_eq!`: a failure would print the whole label.
    assert!(back == shard);
}

#[test]
fn a_store_neither_writes_nor_reads_past_its_own_limit() {
    let root = TempRoot::new("json-store-limit");
    let path = root.path().join("small.json");
    let store = JsonStore::new(Arc::new(PhysicalFileSystem), path.clone(), 1).with_max_bytes(16);

    let written = store.replace_typed(&serde_json::json!({ "a": "0123456789" }));
    assert!(matches!(written, Err(StoreError::TooLarge)), "{written:?}");
    assert!(!path.exists());

    fs::write(&path, r#"{"version":1,"a":"0123456789"}"#).expect("write");
    let read = store.read_typed::<serde_json::Value>();
    assert!(matches!(read, Err(StoreError::Damaged)), "{read:?}");
}

#[test]
fn newer_shard_is_left_alone() {
    let fixture = Fixture::new();
    let content = r#"{"version":2,"anything":[]}"#;
    fixture.put_shard(content);
    assert!(matches!(fixture.store.read_shard(FOLDER), Err(StoreError::Newer)));
    let written = fixture.store.write_shard(&scanned(three(), OFF));
    assert!(matches!(written, Err(StoreError::Newer)));
    assert_eq!(fs::read_to_string(fixture.shard_file(FOLDER)).expect("shard"), content);
}

#[test]
fn shard_of_another_folder_under_the_same_name_is_ignored_and_logged() {
    let fixture = Fixture::new();
    let mut other = scanned(three(), OFF);
    other.folder = r"E:\Other".to_owned();
    fixture.store.write_shard(&other).expect("write");
    fs::copy(fixture.shard_file(&other.folder), fixture.shard_file(FOLDER)).expect("copy");

    assert_eq!(fixture.store.read_shard(FOLDER).expect("read"), None);
    assert!(fixture.log.contains(LogLevel::Warn, r"E:\Other"));
}

#[test]
fn without_library_json_nothing_is_read_or_created() {
    let fixture = Fixture::new();
    assert!(fixture.store.roots().expect("roots").is_empty());
    assert!(!fixture.store.remove_root(FOLDER).expect("remove"));
    assert_eq!(fixture.store.read_shard(FOLDER).expect("read"), None);
    assert!(!fixture.roots_file.exists());
    assert!(!fixture.index_dir.exists());
}

#[test]
fn roots_are_added_once_and_removed() {
    let fixture = Fixture::new();
    assert!(fixture.store.add_root(FOLDER).expect("add"));
    assert!(!fixture.store.add_root("d:/photos/").expect("add"));
    assert!(fixture.store.add_root(r"E:\More").expect("add"));
    assert_eq!(fixture.store.roots().expect("roots"), [FOLDER, r"E:\More"]);
    assert!(fixture.store.remove_root(r"D:\PHOTOS\").expect("remove"));
    assert!(!fixture.store.remove_root(FOLDER).expect("remove"));
    assert_eq!(fixture.store.roots().expect("roots"), [r"E:\More"]);
}

#[test]
fn roots_keep_the_fields_of_a_later_build() {
    let fixture = Fixture::new();
    let content = r#"{"version":1,"note":"keep","roots":[{"path":"E:\\More","colour":3}]}"#;
    fs::write(&fixture.roots_file, content).expect("write");
    assert!(fixture.store.add_root(FOLDER).expect("add"));
    let text = fs::read_to_string(&fixture.roots_file).expect("library.json");
    assert!(text.contains(r#""note":"keep""#), "{text}");
    assert!(text.contains(r#""colour":3"#), "{text}");
    assert_eq!(text.matches(r#""version""#).count(), 1, "{text}");
    assert_eq!(fixture.store.roots().expect("roots"), [r"E:\More", FOLDER]);
}

#[test]
fn damaged_or_newer_library_json_is_never_overwritten() {
    for (content, newer) in [
        ("not json", false),
        (r#"{"version":1,"roots":5}"#, false),
        (r#"{"version":2,"roots":[]}"#, true),
    ] {
        let fixture = Fixture::new();
        fs::write(&fixture.roots_file, content).expect("write");
        let expected = |result: Result<bool, StoreError>| match result {
            Err(StoreError::Newer) => newer,
            Err(StoreError::Damaged) => !newer,
            _ => false,
        };
        assert!(expected(fixture.store.add_root(FOLDER)), "{content}");
        assert!(expected(fixture.store.remove_root(FOLDER)), "{content}");
        assert!(fixture.store.roots().is_err(), "{content}");
        assert_eq!(fs::read_to_string(&fixture.roots_file).expect("library.json"), content);
    }
}

#[test]
fn a_shard_is_deleted_only_when_what_it_holds_is_unwanted() {
    let fixture = Fixture::new();
    fixture.store.write_shard(&scanned(three(), OFF)).expect("write");
    let file = fixture.shard_file(FOLDER);

    let kept = fixture.store.delete_shard_file_if(&file, |held| held.photos.is_empty());
    assert!(matches!(kept, Ok(false)));
    assert!(file.exists());

    let gone = fixture.store.delete_shard_file_if(&file, |held| held.folder == FOLDER);
    assert!(matches!(gone, Ok(true)));
    assert!(!file.exists());
    assert!(matches!(fixture.store.delete_shard_file_if(&file, |_| true), Ok(false)));

    fixture.put_shard(r#"{"version":2,"anything":[]}"#);
    let newer = fixture.store.delete_shard_file_if(&file, |_| true);
    assert!(matches!(newer, Err(StoreError::Newer)));
    assert!(file.exists());
}

#[test]
fn a_shard_head_is_read_without_its_photos() {
    let fixture = Fixture::new();
    fixture.put_shard(r#"{"version":1,"folder":"D:\\Photos","stale":{"reread":true},"photos":[{}]}"#);
    let file = fixture.shard_file(FOLDER);

    let head = fixture.store.read_shard_head(&file).expect("read").expect("head");

    assert_eq!(head.folder, FOLDER);
    assert!(head.needs_update());
    // Not a whole index: no settings, and a photo record without a name.
    assert_eq!(fixture.store.read_shard_file(&file).expect("read"), None);

    let other = fixture.index_dir.join("other.json");
    fs::copy(&file, &other).expect("copy");
    assert_eq!(fixture.store.read_shard_head(&other).expect("read"), None);
}

/// A record as an index made before texts were stored holds it.
const OLD_SHARD: &str = r#"{"version":1,"folder":"D:\\Photos","marks":{"jpegXmp":false},
"photos":[{"n":"a.jpg","s":10,"t":1,"r":4},{"n":"b.jpg","s":20,"t":2,"tx":{}}]}"#;

#[test]
fn an_index_without_texts_says_they_are_unknown_and_reads_them_again() {
    let fixture = Fixture::new();
    fixture.put_shard(OLD_SHARD);
    let old = fixture.store.read_shard(FOLDER).expect("read").expect("shard");
    let texts = |record: &PhotoRecord| record.meta().xmp.ready().expect("read").texts.clone();
    assert_eq!(texts(&old.photos[0]), Texts::Unknown);
    assert_eq!(texts(&old.photos[1]), Texts::None);

    let listing = complete(vec![photo("a.jpg", 10, 1), photo("b.jpg", 20, 2)]);
    let plan = diff(Some(&old), &listing, OFF);
    assert_eq!(plan.read, [0]);
    // A scan that stops here keeps what the index knew.
    assert!(!plan.records[0].is_unread());
    assert_eq!(plan.records[0].meta(), old.photos[0].meta());
}

#[test]
fn stored_texts_are_cut_to_their_limits() {
    let fixture = Fixture::new();
    let mut shard = scanned(vec![photo("a.jpg", 10, 1)], OFF);
    let long = "\u{1ec7}".repeat(2000);
    shard.photos[0].set_xmp(&XmpMeta {
        texts: words(&long, &long, &[long.as_str(), "second"]),
        ..xmp()
    });
    fixture.store.write_shard(&shard).expect("write");
    let written = fs::read_to_string(fixture.shard_file(FOLDER)).expect("shard");
    // 384 + 768 + 256 bytes of text and no more, each cut between characters; the second creator does not fit.
    assert_eq!(written.matches('\u{1ec7}').count(), 128 + 256 + 85);
    assert!(!written.contains("second"));
}
