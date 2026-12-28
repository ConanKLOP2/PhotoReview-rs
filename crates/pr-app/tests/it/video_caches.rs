//! Rust-only: the capture time of a video in the metadata index comes from [`VideoInfoSource`], and no picture reader
//! or cache is asked about it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use pr_app::coordinators::metadata_index::{CheckedMetadataSource, ExifReaders, MetadataSource, PhotoMetadataSource};
use pr_app::video::test_support::FakeVideoSource;
use pr_app::video::{VideoInfo, VideoInfoSource};
use pr_core::abstractions::SourceReadPriority;
use pr_core::catalog::types::CatalogEntry;
use pr_core::library::meta::{Loaded, PhotoMeta};
use pr_core::library::view::{Filter, SortKey, SortSpec, plan_view};
use pr_core::metadata::LabelNames;
use pr_core::time::DateTimeUtc;
use pr_imaging::exif_summary::ExifSummary;
use pr_imaging::metadata_reader::{ExifRead, ExifReader};
use pr_test_support::FakeFileSystem;

const EARLY: &str = r"C:\p\a.jpg";
const CLIP: &str = r"C:\p\b.mp4";
const LATE: &str = r"C:\p\c.jpg";

fn time(second: i64) -> DateTimeUtc {
    DateTimeUtc::from_ticks(638_000_000_000_000_000 + second * 10_000_000).expect("valid ticks")
}

/// Every photo was taken at second 10, but [`LATE`] at second 30. Records what it was asked.
#[derive(Default)]
struct Reader(Mutex<Vec<String>>);

impl ExifReader for Reader {
    fn read_exif(&self, path: &str, _priority: SourceReadPriority) -> ExifRead {
        self.0.lock().expect("reads").push(path.to_owned());
        ExifRead::Found(ExifSummary {
            date_taken: Some(time(if path == LATE { 30 } else { 10 })),
            ..ExifSummary::default()
        })
    }
}

struct Fixture {
    reader: Arc<Reader>,
    cached: Arc<Mutex<Vec<String>>>,
    source: PhotoMetadataSource,
}

fn fixture(videos: Option<Arc<dyn VideoInfoSource>>) -> Fixture {
    let reader = Arc::new(Reader::default());
    let cached = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::clone(&cached);
    let source = PhotoMetadataSource::new(
        Arc::new(FakeFileSystem::new()),
        Arc::new(LabelNames::default),
        Box::new(move |photo: &str| {
            asked.lock().expect("cached").push(photo.to_owned());
            None
        }),
        ExifReaders {
            jpeg: reader.clone(),
            raw: reader.clone(),
            other: reader.clone(),
        },
    );
    let source = match videos {
        Some(videos) => source.with_videos(videos),
        None => source,
    };
    Fixture { reader, cached, source }
}

/// One video, taken at second 20.
fn videos() -> Arc<dyn VideoInfoSource> {
    let info = VideoInfo {
        captured_local: Some(time(20)),
        ..VideoInfo::default()
    };
    Arc::new(FakeVideoSource {
        videos: HashMap::from([(CLIP.to_owned(), info)]),
    })
}

#[test]
fn a_video_sorts_by_the_capture_time_of_its_properties() {
    let f = fixture(Some(videos()));
    let entries: Vec<CatalogEntry> = [LATE, CLIP, EARLY]
        .iter()
        .map(|path| CatalogEntry::new(*path).expect("path"))
        .collect();
    let metas: HashMap<String, PhotoMeta> = entries
        .iter()
        .map(|entry| {
            let meta = PhotoMeta {
                exif: Loaded::Ready(f.source.exif(entry.path())),
                ..PhotoMeta::default()
            };
            (entry.path().to_owned(), meta)
        })
        .collect();

    let plan = plan_view(
        &entries,
        |entry| metas.get(entry.path()),
        &Filter::default(),
        Some(SortSpec {
            key: SortKey::CaptureDate,
            descending: false,
        }),
    );

    let order: Vec<&str> = plan.visible.iter().map(|&at| entries[at].path()).collect();
    assert_eq!(order, [EARLY, CLIP, LATE]);
    assert_eq!(*f.reader.0.lock().expect("reads"), [LATE, EARLY]);
    assert_eq!(*f.cached.lock().expect("cached"), [LATE, EARLY]);
}

#[test]
fn a_video_that_cannot_be_read_is_unreadable_for_the_index() {
    let missing = r"C:\p\gone.mp4";
    for source in [Some(videos()), None] {
        let f = fixture(source);
        assert_eq!(f.source.exif(missing), None);
        assert!(f.source.try_exif(missing).is_err());
        assert!(f.reader.0.lock().expect("reads").is_empty());
        assert!(f.cached.lock().expect("cached").is_empty());
    }
}

#[test]
fn the_stored_values_of_a_video_hold_its_capture_time() {
    let f = fixture(Some(videos()));
    let exif = f.source.try_exif(CLIP).expect("read").expect("values");
    assert_eq!(exif.captured, Some(time(20)));
    assert_eq!((exif.camera, exif.lens, exif.iso), (None, None, None));
}

#[test]
fn the_picture_readers_leave_a_video_alone() {
    let reader = Arc::new(Reader::default());
    let readers = ExifReaders {
        jpeg: reader.clone(),
        raw: reader.clone(),
        other: reader.clone(),
    };
    assert_eq!(readers.read_exif(CLIP, SourceReadPriority::Preload), ExifRead::Absent);
    assert!(reader.0.lock().expect("reads").is_empty());
}
