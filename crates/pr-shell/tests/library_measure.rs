//! Rust-only measurement of the library index with many photos (LI8). No C# twin. It has a binary of its own because
//! the peak working set belongs to the process: no other test may be added here (the header read is measured in
//! `library_measure_header.rs`). The data is synthetic and lies in a `TempRoot`; the file cache of
//! Windows is warm, so the read times are not those of a cold disk.
//!
//! `cargo test --release --locked -p pr-shell --test library_measure -- --ignored --nocapture --test-threads=1`

#![cfg(windows)]

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pr_app::coordinators::library_query::{LibraryQueryError, LibraryQueryRequest, LibraryQueryRunner};
use pr_app::coordinators::library_scan::ScanOptions;
use pr_app::coordinators::metadata_index::{CheckedMetadataSource, PreloadGate};
use pr_core::abstractions::{FileStat, NullLog};
use pr_core::edit::store::EditStore;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::index::{LibraryStore, PhotoRecord, PhotoStamps, SettingsMarks, Shard, Staleness};
use pr_core::library::meta::{CaptureDay, ExifMeta, Stars, XmpMeta};
use pr_core::library::query::{MatchMode, Query, RatingRule, Rule};
use pr_core::metadata::LabelNames;
use pr_core::model::RawPairMode;
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_platform_win::test_support::process_peak_working_set_bytes;
use pr_test_support::TempRoot;

/// (photos, folders), the smaller first: the peak working set only grows.
const CASES: [(usize, usize); 4] = [(10_000, 100), (10_000, 1_000), (100_000, 100), (100_000, 1_000)];
/// Only a hang or a broken algorithm comes near it.
const GENEROUS: Duration = Duration::from_secs(120);

/// No photo of this measurement is opened.
struct NoSource;

impl CheckedMetadataSource for NoSource {
    fn stored_label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn try_exif(&self, _photo: &str) -> io::Result<Option<ExifMeta>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn try_xmp(
        &self,
        _photo: &str,
        _sidecar: Option<&Path>,
        _names: &LabelNames,
        _embedded: bool,
    ) -> io::Result<XmpMeta> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// The query asks the gate for the first time before it lists the first folder with a hit. With `stop`, that moment
/// is noted and the query is canceled there.
#[derive(Default)]
struct Gate {
    stop: Option<CancelToken>,
    asked: Mutex<Option<Instant>>,
}

impl PreloadGate for Gate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        if let Some(stop) = &self.stop {
            self.asked.lock().expect("asked").get_or_insert_with(Instant::now);
            stop.cancel();
        }
        true
    }
}

struct Library {
    temp: TempRoot,
    store: Arc<LibraryStore>,
}

fn ticks(at: usize) -> DateTimeUtc {
    let at = i64::try_from(at).expect("small");
    DateTimeUtc::from_ticks(638_000_000_000_000_000 + at * 10_000_000).expect("ticks")
}

/// Ten photos of all have five stars; every seventh of the others has four.
fn stars_of(photo: usize, photos: usize) -> u8 {
    if photo % (photos / 10) == 0 {
        5
    } else if photo % 7 == 0 {
        4
    } else {
        1
    }
}

fn record(photo: usize, photos: usize) -> PhotoRecord {
    let at = ticks(photo);
    let stamps = PhotoStamps {
        file: FileStat {
            length: 8_000_000 + photo as u64,
            last_write_utc: at,
        },
        sidecar: None,
    };
    let mut record = PhotoRecord::unread(format!("IMG_{photo:06}.jpg"), Some(stamps));
    let exif = ExifMeta {
        camera: Some("TestMake TestModel Mark IV".to_owned()),
        lens: Some("TestLens 24-70mm f/2.8 II".to_owned()),
        iso: Some(400),
        captured: Some(at),
    };
    let xmp = XmpMeta {
        rating: Stars::from_value(i64::from(stars_of(photo, photos))),
        keywords: vec!["Holiday".to_owned(), "Harbour".to_owned()].into(),
        ..XmpMeta::default()
    };
    record.set_read(Some(&exif), &xmp);
    record
}

/// An index of `photos` photos in `folders` folders. The folders are there and empty.
fn build(photos: usize, folders: usize) -> Library {
    let temp = TempRoot::new("library-measure");
    let store = Arc::new(LibraryStore::new(
        Arc::new(PhysicalFileSystem),
        Arc::new(NullLog),
        temp.join("library.json"),
        temp.join("library-index"),
    ));
    let root = temp.join("photos");
    store.add_root(&root.to_string_lossy()).expect("root");
    let per_folder = photos / folders;
    for folder in 0..folders {
        let path = root.join(format!("folder {folder:04}"));
        std::fs::create_dir_all(&path).expect("folder");
        let first = folder * per_folder;
        let shard = Shard {
            folder: path.to_string_lossy().into_owned(),
            marks: SettingsMarks::default(),
            stale: Staleness::default(),
            changes: 0,
            photos: (first..first + per_folder).map(|photo| record(photo, photos)).collect(),
        };
        store.write_shard(&shard).expect("shard");
    }
    Library { temp, store }
}

impl Library {
    fn runner(&self, gate: Arc<Gate>) -> LibraryQueryRunner {
        let files = Arc::new(PhysicalFileSystem);
        LibraryQueryRunner::new(
            files.clone(),
            Arc::new(NoSource),
            gate,
            Arc::clone(&self.store),
            Arc::new(EditStore::new(files.clone(), self.temp.join("edits.json"))),
            Arc::new(CollectionStore::new(files, self.temp.join("collections.json"))),
            Arc::new(NullLog),
        )
    }

    /// The time of a query up to the listing of the first folder with a hit; then checks that it has `hits` hits.
    fn query(&self, stars: u8, hits: usize) -> Duration {
        let request = LibraryQueryRequest {
            query: Query {
                match_mode: MatchMode::All,
                rules: vec![Rule::Rating(RatingRule::AtLeast(Stars::from_value(i64::from(stars))))],
            },
            folders: None,
            options: ScanOptions {
                raw_enabled: true,
                webp_heic_enabled: false,
                jpeg_xmp: false,
            },
            pair_mode: RawPairMode::PreferJpeg,
            today: CaptureDay::of(DateTimeUtc::MIN),
        };
        let cancel = CancelToken::new();
        let gate = Arc::new(Gate {
            stop: Some(cancel.clone()),
            asked: Mutex::default(),
        });
        let started = Instant::now();
        let stopped = self.runner(Arc::clone(&gate)).run(&request, &cancel);
        assert!(matches!(stopped, Err(LibraryQueryError::Canceled)), "{stopped:?}");
        let asked = gate.asked.lock().expect("asked").expect("a folder with a hit");

        // Not timed: the folders are empty, so every hit of the index is a missing photo.
        let full = self.runner(Arc::default()).run(&request, &CancelToken::new());
        assert_eq!(full.expect("query").missing, hits);
        asked.duration_since(started)
    }
}

#[test]
#[ignore = "manual: measurement, release build, about a minute"]
fn library_index_with_many_photos() {
    for (photos, folders) in CASES {
        let library = build(photos, folders);
        let files = library.store.shard_files().expect("files");
        assert_eq!(files.len(), folders);
        let bytes: u64 = files
            .iter()
            .map(|file| std::fs::metadata(file).expect("stat").len())
            .sum();

        let started = Instant::now();
        let read: usize = files
            .iter()
            .map(|file| {
                let shard = library.store.read_shard_file(file).expect("read").expect("shard");
                shard.photos.len()
            })
            .sum();
        let read_all = started.elapsed();
        assert_eq!(read, photos);

        let five = 10;
        let at_least_four = (0..photos).filter(|&photo| stars_of(photo, photos) >= 4).count();
        let few = library.query(5, five);
        let many = library.query(4, at_least_four);
        let peak = process_peak_working_set_bytes().expect("peak working set");

        println!(
            "{photos} photos in {folders} folders: {bytes} bytes on disk ({} per photo), read all {read_all:?}, \
             query with {five} hits {few:?}, with {at_least_four} hits {many:?}, peak working set so far {peak} bytes",
            bytes / photos as u64
        );
        assert!(read_all < GENEROUS && few < GENEROUS && many < GENEROUS);
    }
}
