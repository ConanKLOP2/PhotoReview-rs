//! What a badge read costs, and what is forgotten when a photo leaves its folder
//! (ADR-D-2026-12-24-badge-sidecar-first). Rust-only, no C# counterpart.

use crate::support;

use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::{Arc, Mutex};

use pr_app::coordinators::metadata::{
    MetadataCoordinator, MetadataEvent, MetadataFailure, MetadataWriter, SettingsMetadataWriter,
};
use pr_core::abstractions::{FileReplacer, SystemClock};
use pr_core::metadata::{Flag, Label, Rating, Replaced, XmpChange, XmpMetadata};
use pr_core::model::RawPairMode;
use pr_test_support::{FakeFileSystem, FsOp};
use support::main_env::{EnvOptions, MainEnv, ManualRunner};
use support::preview_fakes::lock;

const PHOTO: &str = r"C:\photos\a.cr3";
const JPEG: &str = r"C:\photos\a.jpg";
const SIDECAR: &str = r"C:\photos\a.xmp";
const SETTINGS: &str = r"C:\data\metadata-settings.json";

/// A read never replaces a file.
struct NoReplacer;

impl FileReplacer for NoReplacer {
    fn is_read_only(&self, _path: &Path) -> io::Result<bool> {
        Err(io::Error::from(ErrorKind::Unsupported))
    }

    fn replace(&self, _target: &Path, _replacement: &Path, _displaced: &Path) -> io::Result<()> {
        Err(io::Error::from(ErrorKind::Unsupported))
    }
}

/// The production reader over a disk holding a RAW and its JPEG, with a custom name for the red label.
fn reader() -> (Arc<FakeFileSystem>, SettingsMetadataWriter) {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(PHOTO, b"x");
    disk.add_file(JPEG, b"x");
    disk.add_file(SETTINGS, br#"{"labelNames":{"red":"Rot"}}"#);
    let writer = SettingsMetadataWriter::new(
        disk.clone(),
        Arc::new(NoReplacer),
        Arc::new(SystemClock),
        SETTINGS.into(),
        r"C:\data\xmp-backup".into(),
    );
    (disk, writer)
}

const RED_SIDECAR: &str = concat!(
    r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">"#,
    r#"<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Label="Rot"/>"#,
    "</rdf:RDF></x:xmpmeta>"
);

#[test]
fn a_read_without_a_sidecar_loads_no_settings_and_lists_no_folder() {
    let (disk, writer) = reader();
    for photo in [PHOTO, JPEG] {
        assert_eq!(writer.read(photo), Some(XmpMetadata::default()), "{photo}");
    }
    assert_eq!(disk.count(FsOp::OpenRead), 2);
    assert_eq!(disk.count(FsOp::ReadText), 0);
    assert_eq!(disk.count(FsOp::EnumerateFiles), 0);
}

#[test]
fn a_read_with_a_sidecar_uses_the_label_names_of_the_settings_file() {
    let (disk, writer) = reader();
    disk.add_file(SIDECAR, RED_SIDECAR.as_bytes());
    assert_eq!(writer.read(PHOTO).and_then(|values| values.label), Some(Label::Red));
    assert_eq!(disk.count(FsOp::OpenRead), 1);
    assert_eq!(disk.count(FsOp::ReadText), 1);
}

#[test]
fn a_sidecar_that_cannot_be_read_keeps_the_known_values() {
    let (disk, writer) = reader();
    disk.add_file(SIDECAR, RED_SIDECAR.as_bytes());
    disk.fail(FsOp::OpenRead, SIDECAR, ErrorKind::PermissionDenied);
    assert_eq!(writer.read(PHOTO), None);
}

// ---- a photo that leaves its folder ------------------------------------------------------------------------------------------

/// Every sidecar says `stars`; `None`: it cannot be read just now. Writes change nothing.
struct Stars(Mutex<Option<u8>>);

impl Stars {
    fn new(stars: u8) -> Arc<Self> {
        Arc::new(Self(Mutex::new(Some(stars))))
    }

    fn set(&self, stars: Option<u8>) {
        *lock(&self.0) = stars;
    }
}

impl MetadataWriter for Stars {
    fn write(
        &self,
        _photo: &str,
        _change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        Ok(Replaced::Nothing)
    }

    fn read(&self, _photo: &str) -> Option<XmpMetadata> {
        (*lock(&self.0)).map(|stars| XmpMetadata {
            rating: Rating::new(stars),
            ..XmpMetadata::default()
        })
    }
}

struct Queue {
    coordinator: MetadataCoordinator,
    runner: Arc<ManualRunner>,
    events: Arc<Mutex<Vec<MetadataEvent>>>,
}

impl Queue {
    fn new(writer: Arc<Stars>) -> Self {
        let runner = ManualRunner::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let coordinator = MetadataCoordinator::new(writer, runner.clone(), move |event| lock(&sink).push(event));
        Self {
            coordinator,
            runner,
            events,
        }
    }

    fn deliver(&mut self) {
        let events: Vec<MetadataEvent> = lock(&self.events).drain(..).collect();
        for event in events {
            assert!(self.coordinator.complete(event).is_none());
        }
    }

    fn read(&mut self, photo: &str) {
        self.coordinator.request_read(photo);
        self.runner.run_all();
        self.deliver();
    }

    fn stars(&self, photo: &str) -> Option<u8> {
        self.coordinator.value(photo).rating.map(Rating::stars)
    }
}

#[test]
fn a_removed_photo_takes_the_saved_values_of_its_sidecar() {
    let mut queue = Queue::new(Stars::new(5));
    queue.read(JPEG);
    assert_eq!(queue.stars(PHOTO), Some(5));

    queue.coordinator.forget_removed(JPEG);

    assert_eq!(queue.coordinator.value(JPEG), XmpMetadata::default());
    assert_eq!(queue.coordinator.value(PHOTO), XmpMetadata::default());
}

#[test]
fn a_read_reported_after_its_photo_left_is_ignored() {
    let mut queue = Queue::new(Stars::new(5));
    queue.coordinator.request_read(PHOTO);
    queue.runner.run_all();

    queue.coordinator.forget_removed(PHOTO);
    queue.deliver();

    assert_eq!(queue.coordinator.value(PHOTO), XmpMetadata::default());
    assert!(!queue.coordinator.is_reading());
}

#[test]
fn a_read_asked_after_the_removal_counts() {
    let mut queue = Queue::new(Stars::new(5));
    queue.coordinator.forget_removed(PHOTO);
    queue.read(PHOTO);
    assert_eq!(queue.stars(PHOTO), Some(5));
}

#[test]
fn a_waiting_change_stays_over_the_forgotten_values() {
    let mut queue = Queue::new(Stars::new(5));
    queue.read(PHOTO);
    queue.coordinator.submit(PHOTO, XmpChange::Flag(Flag::Rejected));

    queue.coordinator.forget_removed(PHOTO);

    let shown = queue.coordinator.value(PHOTO);
    assert_eq!((shown.rating, shown.flag), (None, Some(Flag::Rejected)));
}

/// A window over `files` in one folder with rating on, the first one on screen and read.
fn window(files: &[&str], writer: &Arc<Stars>, pair_mode: Option<RawPairMode>) -> (MainEnv, String) {
    let mut env = MainEnv::with_options(EnvOptions {
        settings: Box::new(move |settings| {
            settings.raw_support_enabled = pair_mode.is_some();
            if let Some(mode) = pair_mode {
                settings.raw_pair_mode = mode;
            }
        }),
        ..EnvOptions::default()
    });
    env.vm.set_metadata_writer(writer.clone(), true);
    let (folder, _) = env.images("album", files);
    env.open(&folder);
    (env, folder)
}

fn stars_of(env: &MainEnv, folder: &str, name: &str) -> Option<u8> {
    let path = Path::new(folder).join(name).to_string_lossy().into_owned();
    env.vm.metadata_value(&path).rating.map(Rating::stars)
}

#[test]
fn a_recycled_photo_leaves_no_value_under_its_name() {
    let writer = Stars::new(5);
    let (mut env, folder) = window(&["1.jpg", "2.jpg"], &writer, None);
    assert_eq!(stars_of(&env, &folder, "1.jpg"), Some(5));

    env.vm.recycle();
    env.settle();

    assert_eq!(stars_of(&env, &folder, "1.jpg"), None);
}

#[test]
fn the_only_photo_brought_back_by_undo_is_read_again() {
    let writer = Stars::new(5);
    let (mut env, folder) = window(&["1.jpg"], &writer, None);
    env.vm.recycle();
    env.settle();
    writer.set(Some(3));

    env.vm.undo();
    env.settle();

    assert_eq!(stars_of(&env, &folder, "1.jpg"), Some(3));
}

#[test]
fn removing_a_jpeg_reads_the_shared_sidecar_again_for_its_raw() {
    let writer = Stars::new(4);
    let (mut env, folder) = window(&["1.jpg", "1.raf"], &writer, Some(RawPairMode::Separate));
    assert_eq!(stars_of(&env, &folder, "1.raf"), Some(4));

    env.vm.recycle();
    env.settle();

    assert_eq!(stars_of(&env, &folder, "1.raf"), Some(4));
}
