//! Keyword and text changes through the write queue, the writer, Undo and the view model. Rust-only, no C# counterpart. The
//! coordinator tests run on an in-memory disk, the view model tests on files under a `TempRoot`; all are synthetic.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::metadata::{
    BatchChange, MetadataCoordinator, MetadataEvent, MetadataFailure, MetadataWriter, NotSaved, Place,
    SettingsMetadataWriter,
};
use pr_app::coordinators::metadata_index::{MetadataIndex, MetadataSource, Needs, PreloadGate};
use pr_app::localization::batch_rating_texts;
use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::meta::{ExifMeta, XmpMeta};
use pr_core::metadata::{
    Flag, KeywordEdit, LabelNames, Rating, Replaced, SidecarError, TextEdit, TextField, XmpChange, XmpMetadata, patch,
    patch_jpeg, read, read_jpeg_xmp,
};
use pr_core::model::RawPairMode;
use pr_test_support::{FakeFileSystem, FsOp};

use crate::support;
use support::main_env::{EnvOptions, MainEnv, ManualRunner};
use support::preview_fakes::lock;

const RAW: &str = r"C:\photos\a.cr3";
const PAIR_JPEG: &str = r"C:\photos\a.jpg";
const SIDECAR: &str = r"C:\photos\a.xmp";
const SETTINGS: &str = r"C:\data\metadata-settings.json";
const DATE: &str = "2030-01-01T00:00:00Z";

fn strings(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

fn add(words: &[&str]) -> XmpChange {
    XmpChange::Keywords(KeywordEdit::adding(strings(words)))
}

fn jpeg() -> Vec<u8> {
    let segment = |code: u8, payload: &[u8]| {
        let length = u16::try_from(payload.len() + 2).expect("short segment");
        [&[0xFF, code][..], &length.to_be_bytes(), payload].concat()
    };
    [
        vec![0xFF, 0xD8],
        segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]),
        segment(0xDA, &[1, 1, 0, 0, 63, 0]),
        vec![7, 0xFF, 0xD9],
    ]
    .concat()
}

fn jpeg_holding(words: &[&str]) -> Vec<u8> {
    patch_jpeg(&jpeg(), &add(words), &LabelNames::default(), DATE)
        .expect("patch")
        .expect("a change")
}

fn sidecar_holding(words: &[&str]) -> Vec<u8> {
    let empty = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF \
                 xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description \
                 xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmp:Rating=\"1\"></rdf:Description></rdf:RDF></x:xmpmeta>";
    patch(empty.as_bytes(), &add(words), &LabelNames::default(), DATE)
        .expect("patch")
        .expect("a change")
}

/// `ReplaceFileW` on the in-memory disk, with files that can be read-only.
struct Replacer {
    disk: Arc<FakeFileSystem>,
    read_only: Mutex<HashSet<PathBuf>>,
}

impl FileReplacer for Replacer {
    fn is_read_only(&self, path: &Path) -> io::Result<bool> {
        Ok(lock(&self.read_only).contains(path))
    }

    fn replace(&self, target: &Path, replacement: &Path, displaced: &Path) -> io::Result<()> {
        self.disk.move_file(target, displaced)?;
        self.disk.move_file(replacement, target)
    }
}

struct Rig {
    disk: Arc<FakeFileSystem>,
    replacer: Arc<Replacer>,
    coordinator: MetadataCoordinator,
    runner: Arc<ManualRunner>,
    events: Arc<Mutex<Vec<MetadataEvent>>>,
}

impl Rig {
    fn new(jpeg_on: bool) -> Self {
        Self::with_cloud_check(jpeg_on, |_| false)
    }

    fn with_cloud_check(jpeg_on: bool, cloud_only: fn(&Path) -> bool) -> Self {
        let disk = Arc::new(FakeFileSystem::new());
        disk.add_file(RAW, b"raw");
        disk.add_file(PAIR_JPEG, &jpeg());
        let settings = format!(r#"{{"ratingEnabled":true,"jpegXmp":{jpeg_on}}}"#);
        disk.add_file(SETTINGS, settings.as_bytes());
        let replacer = Arc::new(Replacer {
            disk: disk.clone(),
            read_only: Mutex::new(HashSet::new()),
        });
        let writer = Arc::new(
            SettingsMetadataWriter::new(
                disk.clone(),
                replacer.clone(),
                Arc::new(SystemClock),
                SETTINGS.into(),
                r"C:\data\xmp-backup".into(),
            )
            .with_cloud_check(cloud_only),
        );
        let runner = ManualRunner::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let coordinator = MetadataCoordinator::new(writer, runner.clone(), move |event| lock(&sink).push(event));
        Self {
            disk,
            replacer,
            coordinator,
            runner,
            events,
        }
    }

    /// Runs the worker; returns the number of reports and what has to be told.
    fn settle(&mut self) -> (usize, Vec<NotSaved>) {
        self.runner.run_all();
        let events: Vec<MetadataEvent> = lock(&self.events).drain(..).collect();
        let reports = events.len();
        let failed = events
            .into_iter()
            .filter_map(|event| self.coordinator.complete(event))
            .collect();
        (reports, failed)
    }

    fn undo(&mut self) {
        let record = self.coordinator.take_undo().expect("record").restorable();
        let previous = record.previous.clone().expect("previous");
        self.coordinator.submit_undo(&record, previous);
        let (_, failed) = self.settle();
        assert!(failed.is_empty(), "{failed:?}");
    }

    fn values(&self, path: &str) -> XmpMetadata {
        let bytes = self.disk.file_content(path).expect("sidecar");
        read(&bytes, &LabelNames::default()).expect("xmp")
    }

    fn words(&self, path: &str) -> Vec<String> {
        self.values(path).keywords.to_vec()
    }

    fn jpeg_words(&self) -> Vec<String> {
        read_jpeg_xmp(self.disk.as_ref(), PAIR_JPEG, &LabelNames::default())
            .expect("jpeg")
            .keywords
            .to_vec()
    }
}

#[test]
fn a_second_keyword_does_not_replace_the_one_that_still_waits() {
    let mut rig = Rig::new(false);
    rig.coordinator.submit(RAW, add(&["a"]));
    rig.coordinator.submit(RAW, add(&["b"]));
    let (reports, failed) = rig.settle();
    assert_eq!((reports, failed.len()), (2, 0));
    assert_eq!(rig.words(SIDECAR), ["a", "b"]);
}

#[test]
fn one_undo_of_a_batch_leaves_the_word_a_photo_had_before() {
    let mut rig = Rig::new(false);
    let photos = [r"C:\photos\1.cr3", r"C:\photos\2.cr3", r"C:\photos\3.cr3"];
    for photo in photos {
        rig.disk.add_file(photo, b"raw");
    }
    rig.disk.add_file(r"C:\photos\2.xmp", &sidecar_holding(&["k"]));
    let batch: Vec<BatchChange> = photos
        .iter()
        .map(|photo| BatchChange {
            photo: (*photo).to_owned(),
            jpeg: None,
        })
        .collect();
    rig.coordinator.submit_batch(&batch, &add(&["k"]), 1);
    assert!(rig.settle().1.is_empty());

    let records = rig.coordinator.take_undo_batch().expect("a batch");
    rig.coordinator.submit_undo_batch(&records);
    assert!(rig.settle().1.is_empty());

    assert!(rig.words(r"C:\photos\1.xmp").is_empty());
    assert_eq!(rig.words(r"C:\photos\2.xmp"), ["k"]);
    assert!(rig.words(r"C:\photos\3.xmp").is_empty());
}

#[test]
fn each_place_of_a_pair_keeps_its_own_words_through_undo() {
    let mut rig = Rig::new(true);
    rig.disk.add_file(SIDECAR, &sidecar_holding(&["s"]));
    rig.disk.add_file(PAIR_JPEG, &jpeg_holding(&["j"]));
    rig.coordinator.submit_to(RAW, add(&["k"]), 0, Some(PAIR_JPEG));
    assert!(rig.settle().1.is_empty());
    assert_eq!(rig.words(SIDECAR), ["s", "k"]);
    assert_eq!(rig.jpeg_words(), ["j", "k"]);

    rig.undo();
    assert_eq!(rig.words(SIDECAR), ["s"]);
    assert_eq!(rig.jpeg_words(), ["j"]);
}

#[test]
fn with_the_jpeg_switch_off_the_photo_file_is_not_touched() {
    let mut rig = Rig::new(false);
    let old = jpeg_holding(&["j"]);
    rig.disk.add_file(PAIR_JPEG, &old);
    rig.coordinator.submit_to(RAW, add(&["k"]), 0, Some(PAIR_JPEG));
    let (_, failed) = rig.settle();
    assert!(
        matches!(
            &failed[..],
            [NotSaved {
                failure: MetadataFailure::Partly {
                    saved: Place::Sidecar,
                    ..
                },
                ..
            }]
        ),
        "{failed:?}"
    );
    assert_eq!(rig.disk.file_content(PAIR_JPEG).expect("jpeg"), old);
    assert_eq!(rig.words(SIDECAR), ["k"]);
}

#[test]
fn a_new_sidecar_of_a_pair_keeps_the_words_the_jpeg_showed() {
    let mut rig = Rig::new(true);
    rig.disk.add_file(PAIR_JPEG, &jpeg_holding(&["x", "y"]));
    rig.coordinator.submit_to(RAW, add(&["z"]), 0, Some(PAIR_JPEG));
    assert!(rig.settle().1.is_empty());
    assert_eq!(rig.words(SIDECAR), ["x", "y", "z"]);
    assert_eq!(rig.jpeg_words(), ["x", "y", "z"]);

    rig.undo();
    assert_eq!(rig.words(SIDECAR), ["x", "y"]);
    assert_eq!(rig.jpeg_words(), ["x", "y"]);
}

#[test]
fn a_sidecar_created_by_a_flag_keeps_the_rating_of_the_jpeg_and_an_undone_rating_goes_back_to_it() {
    let stars = |count| XmpChange::Rating(Rating::new(count).expect("rating"));
    for change in [XmpChange::Flag(Flag::Picked), stars(2)] {
        let mut rig = Rig::new(true);
        let rated = patch_jpeg(&jpeg(), &stars(4), &LabelNames::default(), DATE)
            .expect("patch")
            .expect("a change");
        rig.disk.add_file(PAIR_JPEG, &rated);

        rig.coordinator.submit_to(RAW, change.clone(), 0, Some(PAIR_JPEG));
        assert!(rig.settle().1.is_empty(), "{change:?}");
        if change != stars(2) {
            assert_eq!(rig.values(SIDECAR).rating, Rating::new(4));
        }

        rig.undo();
        assert_eq!(rig.values(SIDECAR).rating, Rating::new(4), "{change:?}");
    }
}

#[test]
fn a_sidecar_created_by_a_rating_or_flag_keeps_the_words_the_jpeg_showed() {
    let rating = XmpChange::Rating(Rating::new(3).expect("rating"));
    for change in [rating, XmpChange::Flag(Flag::Picked)] {
        let mut rig = Rig::new(true);
        rig.disk.add_file(PAIR_JPEG, &jpeg_holding(&["x", "y"]));
        rig.coordinator.submit_to(RAW, change.clone(), 0, Some(PAIR_JPEG));
        assert!(rig.settle().1.is_empty(), "{change:?}");
        assert_eq!(rig.words(SIDECAR), ["x", "y"], "{change:?}");
        let written = rig.values(SIDECAR);
        assert!(
            written.rating == Rating::new(3) || written.flag == Some(Flag::Picked),
            "{change:?}"
        );

        rig.undo();
        assert_eq!(rig.words(SIDECAR), ["x", "y"], "{change:?}");
        assert_eq!(rig.jpeg_words(), ["x", "y"], "{change:?}");
        let values = rig.values(SIDECAR);
        assert_ne!(values.rating, Rating::new(3), "{change:?}");
        assert_ne!(values.flag, Some(Flag::Picked), "{change:?}");
    }
}

#[test]
fn a_rating_gets_its_sidecar_when_the_jpeg_of_the_pair_is_gone() {
    let mut rig = Rig::new(true);
    rig.disk.delete(Path::new(PAIR_JPEG)).expect("delete");
    let rating = XmpChange::Rating(Rating::new(3).expect("rating"));
    rig.coordinator.submit_to(RAW, rating, 0, Some(PAIR_JPEG));

    let (_, failed) = rig.settle();

    assert_eq!(failed.len(), 1, "the JPEG write is still reported");
    assert_eq!(rig.values(SIDECAR).rating, Rating::new(3));
}

#[test]
fn a_rating_gets_its_sidecar_over_jpeg_keywords_that_are_refused() {
    let mut rig = Rig::new(true);
    let mut odd = jpeg_holding(&["x"]);
    for at in 0..odd.len() - 7 {
        if &odd[at..at + 7] == b"rdf:Bag" {
            odd[at..at + 7].copy_from_slice(b"rdf:Alt");
        }
    }
    rig.disk.add_file(PAIR_JPEG, &odd);
    let rating = XmpChange::Rating(Rating::new(3).expect("rating"));
    rig.coordinator.submit_to(RAW, rating, 0, Some(PAIR_JPEG));

    assert!(rig.settle().1.is_empty());

    assert_eq!(rig.values(SIDECAR).rating, Rating::new(3));
}

#[test]
fn a_keyword_pressed_again_after_the_jpeg_failed_is_one_undo() {
    let mut rig = Rig::new(true);
    rig.disk.add_file(PAIR_JPEG, &jpeg_holding(&["x"]));
    lock(&rig.replacer.read_only).insert(PAIR_JPEG.into());
    rig.coordinator.submit_to(RAW, add(&["k"]), 0, Some(PAIR_JPEG));
    assert_eq!(rig.settle().1.len(), 1);
    lock(&rig.replacer.read_only).clear();
    rig.coordinator.submit_to(RAW, add(&["k"]), 0, Some(PAIR_JPEG));
    assert!(rig.settle().1.is_empty());

    rig.undo();
    assert_eq!(rig.words(SIDECAR), ["x"]);
    assert_eq!(rig.jpeg_words(), ["x"]);
}

#[test]
fn no_sidecar_is_made_while_the_jpeg_words_cannot_be_read() {
    let mut rig = Rig::new(true);
    rig.disk.add_file(PAIR_JPEG, &jpeg_holding(&["x", "y"]));
    // Only the first read fails: the JPEG write that follows goes through.
    rig.disk
        .fail_times(FsOp::OpenRead, PAIR_JPEG, io::ErrorKind::PermissionDenied, 1);
    rig.coordinator.submit_to(RAW, add(&["z"]), 0, Some(PAIR_JPEG));
    let (_, failed) = rig.settle();
    assert!(
        matches!(
            &failed[..],
            [NotSaved {
                failure: MetadataFailure::Partly {
                    saved: Place::Jpeg,
                    cause,
                },
                ..
            }] if matches!(**cause, MetadataFailure::Sidecar(SidecarError::Io(_)))
        ),
        "{failed:?}"
    );
    assert!(rig.disk.file_content(SIDECAR).is_none());
    assert_eq!(rig.jpeg_words(), ["x", "y", "z"]);
}

#[test]
fn no_sidecar_is_made_over_jpeg_keywords_that_are_refused() {
    let mut rig = Rig::new(true);
    // `rdf:Alt` is not a keyword list; same length as `rdf:Bag`, so the segment length stays right.
    let mut odd = jpeg_holding(&["x"]);
    let mut replaced = 0;
    for at in 0..odd.len() - 7 {
        if &odd[at..at + 7] == b"rdf:Bag" {
            odd[at..at + 7].copy_from_slice(b"rdf:Alt");
            replaced += 1;
        }
    }
    assert_eq!(replaced, 2);
    rig.disk.add_file(PAIR_JPEG, &odd);
    rig.coordinator.submit_to(RAW, add(&["z"]), 0, Some(PAIR_JPEG));
    let (_, failed) = rig.settle();
    assert!(
        matches!(
            &failed[..],
            [NotSaved {
                failure: MetadataFailure::InJpeg(cause),
                ..
            }] if matches!(**cause, MetadataFailure::Sidecar(SidecarError::Xmp(_)))
        ),
        "{failed:?}"
    );
    assert!(rig.disk.file_content(SIDECAR).is_none());
    assert_eq!(rig.disk.file_content(PAIR_JPEG).expect("jpeg"), odd);
}

#[test]
fn a_photo_not_read_yet_never_shows_a_list_with_only_the_new_word() {
    let mut rig = Rig::new(false);
    rig.disk.add_file(SIDECAR, &sidecar_holding(&["x"]));
    rig.coordinator.submit(RAW, add(&["k"]));
    assert!(rig.coordinator.value(RAW).keywords.is_empty());
    assert!(rig.settle().1.is_empty());
    assert!(rig.coordinator.value(RAW).keywords.is_empty());

    rig.coordinator.request_read(RAW);
    rig.settle();
    assert_eq!(rig.coordinator.value(RAW).keywords.to_vec(), ["x", "k"]);
}

// ---- view model -------------------------------------------------------------------------------------------------------------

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

fn shown_words(env: &MainEnv, photo: &str) -> Vec<String> {
    env.vm.metadata_value(photo).keywords.to_vec()
}

#[test]
fn a_keyword_write_reads_the_file_again_and_shows_what_it_holds() {
    let mut env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        ..EnvOptions::default()
    });
    let settings_file = env.paths.metadata_settings_file();
    std::fs::create_dir_all(settings_file.parent().expect("data folder")).expect("data folder");
    std::fs::write(&settings_file, r#"{"ratingEnabled":true,"jpegXmp":true}"#).expect("settings");
    let file_system: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
    let writer = Arc::new(SettingsMetadataWriter::new(
        file_system,
        Arc::new(RenameReplacer),
        Arc::new(SystemClock),
        settings_file,
        env.root.join("xmp-backup"),
    ));
    env.vm.set_metadata_writer(writer.clone(), true);
    env.vm.set_rating_store(writer);
    env.settle();
    let (folder, _) = env.images("album", &["1.jpg", "1.cr3"]);
    std::fs::write(Path::new(&folder).join("1.jpg"), jpeg_holding(&["x", "y"])).expect("photo");
    env.open(&folder);
    let shown = env.vm.catalog().current().expect("photo").path().to_owned();
    assert_eq!(shown_words(&env, &shown), ["x", "y"]);

    env.vm.apply_metadata(add(&["z"]), false);
    env.settle();
    assert_eq!(shown_words(&env, &shown), ["x", "y", "z"]);

    // Another program saves the sidecar.
    let sidecar = Path::new(&folder).join("1.xmp");
    let bytes = std::fs::read(&sidecar).expect("sidecar");
    let saved = patch(&bytes, &add(&["other"]), &LabelNames::default(), DATE)
        .expect("patch")
        .expect("a change");
    std::fs::write(&sidecar, saved).expect("sidecar");

    env.vm.apply_metadata(add(&["w"]), false);
    env.settle();
    assert_eq!(shown_words(&env, &shown), ["x", "y", "z", "other", "w"]);
}

#[test]
fn a_text_write_reads_the_file_again_and_shows_what_it_holds() {
    let mut env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        ..EnvOptions::default()
    });
    let settings_file = env.paths.metadata_settings_file();
    std::fs::create_dir_all(settings_file.parent().expect("data folder")).expect("data folder");
    std::fs::write(&settings_file, r#"{"ratingEnabled":true,"jpegXmp":false}"#).expect("settings");
    let file_system: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
    let writer = Arc::new(SettingsMetadataWriter::new(
        file_system,
        Arc::new(RenameReplacer),
        Arc::new(SystemClock),
        settings_file,
        env.root.join("xmp-backup"),
    ));
    env.vm.set_metadata_writer(writer.clone(), true);
    env.vm.set_rating_store(writer);
    env.settle();
    let (folder, _) = env.images("album", &["1.jpg", "1.cr3"]);
    env.open(&folder);
    let shown = env.vm.catalog().current().expect("photo").path().to_owned();

    env.vm.apply_metadata(text(&[(TextField::Title, &["T"])]), false);
    env.settle();
    assert_eq!(held(&env.vm.metadata_value(&shown), TextField::Title), ["T"]);

    // Another program saves the sidecar.
    let sidecar = Path::new(&folder).join("1.xmp");
    let bytes = std::fs::read(&sidecar).expect("sidecar");
    let city = text(&[(TextField::City, &["Hue"])]);
    let saved = patch(&bytes, &city, &LabelNames::default(), DATE)
        .expect("patch")
        .expect("a change");
    std::fs::write(&sidecar, saved).expect("sidecar");

    env.vm.apply_metadata(text(&[(TextField::Title, &["U"])]), false);
    env.settle();
    let values = env.vm.metadata_value(&shown);
    assert_eq!(held(&values, TextField::Title), ["U"]);
    assert_eq!(held(&values, TextField::City), ["Hue"]);
}

/// Reads one word and refuses every write.
struct Refusing;

impl MetadataWriter for Refusing {
    fn write(
        &self,
        _photo: &str,
        _change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        Err(MetadataFailure::Folder(io::Error::other("boom")))
    }

    fn read(&self, _photo: &str) -> Option<XmpMetadata> {
        Some(XmpMetadata {
            keywords: strings(&["x"]).into(),
            ..XmpMetadata::default()
        })
    }
}

#[test]
fn a_failed_keyword_write_is_told_and_the_saved_words_show_again() {
    let mut env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| settings.raw_support_enabled = false),
        ..EnvOptions::default()
    });
    env.vm.set_metadata_writer(Arc::new(Refusing), true);
    let (folder, _) = env.images("album", &["1.jpg", "1.cr3"]);
    env.open(&folder);
    let shown = env.vm.catalog().current().expect("photo").path().to_owned();

    env.vm.apply_metadata(add(&["k"]), false);
    assert_eq!(shown_words(&env, &shown), ["x", "k"]);
    env.settle();

    assert_eq!(shown_words(&env, &shown), ["x"]);
    assert_eq!(env.vm.status_text(), "Keywords of 1.jpg was not saved: boom.");
}

// ---- index and texts --------------------------------------------------------------------------------------------------------

#[derive(Default)]
struct Disk(Mutex<Vec<String>>);

impl MetadataSource for Disk {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, _photo: &str, _names: &LabelNames) -> XmpMeta {
        XmpMeta {
            keywords: lock(&self.0).clone().into(),
            ..XmpMeta::default()
        }
    }
}

struct Idle;

impl PreloadGate for Idle {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

#[test]
fn the_index_does_not_guess_keywords_and_reads_them_again_after_the_write() {
    const PHOTO: &str = r"C:\p\a.jpg";
    const XMP: Needs = Needs { exif: false, xmp: true };
    let disk = Arc::new(Disk::default());
    lock(&disk.0).push("x".to_owned());
    let runner = ManualRunner::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let mut index = MetadataIndex::new(disk.clone(), Arc::new(Idle), runner.clone(), move |event| {
        lock(&sink).push(event);
    });
    let settle = |index: &mut MetadataIndex| {
        runner.run_all();
        for event in lock(&events).drain(..) {
            index.complete(event);
        }
    };
    let words = |index: &MetadataIndex| index.meta(PHOTO).xmp.ready().map(|xmp| xmp.keywords.to_vec());

    index.request([PHOTO], XMP);
    settle(&mut index);
    index.note_change(PHOTO, &add(&["k"]));
    assert_eq!(words(&index), Some(strings(&["x"])));

    lock(&disk.0).push("k".to_owned());
    index.forget_change(PHOTO, &add(&["k"]));
    assert_eq!(words(&index), None);
    index.request([PHOTO], XMP);
    settle(&mut index);
    assert_eq!(words(&index), Some(strings(&["x", "k"])));
}

#[test]
fn the_batch_question_names_the_words() {
    let many = add(&["a", "b", "c", "d", "e", "f"]);
    assert_eq!(batch_rating_texts::title("en", &many), "Change keywords");
    assert_eq!(batch_rating_texts::undo_title("vi", &many), "Hoàn tác từ khoá");
    assert_eq!(
        batch_rating_texts::confirm("en", &many, 3, 0, true),
        "Add \"a\", \"b\", \"c\", \"d\", \"e\", … to 3 photos?\n\
         Keywords cannot be written into JPEG files without a RAW.\n\n\
         Ctrl+Z takes it back while the app stays open."
    );
    let remove = XmpChange::Keywords(KeywordEdit::removing(strings(&["a"])));
    assert_eq!(
        batch_rating_texts::confirm("vi", &remove, 2, 0, false),
        "Bỏ \"a\" khỏi 2 ảnh?\n\nCtrl+Z hoàn tác được khi ứng dụng còn mở."
    );
}

// ---- text properties --------------------------------------------------------------------------------------------------------

fn text(set: &[(TextField, &[&str])]) -> XmpChange {
    XmpChange::Text(TextEdit {
        set: set.iter().map(|(field, values)| (*field, strings(values))).collect(),
        only_if: Vec::new(),
    })
}

fn held(values: &XmpMetadata, field: TextField) -> Vec<String> {
    values
        .text
        .as_deref()
        .map(|text| text.get(field).to_vec())
        .unwrap_or_default()
}

#[test]
fn two_edits_of_different_fields_are_both_written() {
    let mut rig = Rig::new(false);
    rig.coordinator.submit(RAW, text(&[(TextField::Title, &["T"])]));
    rig.coordinator.submit(RAW, text(&[(TextField::City, &["Hue"])]));
    let (reports, failed) = rig.settle();
    assert_eq!((reports, failed.len()), (2, 0));
    let values = rig.values(SIDECAR);
    assert_eq!(held(&values, TextField::Title), ["T"]);
    assert_eq!(held(&values, TextField::City), ["Hue"]);
}

#[test]
fn texts_are_shown_over_known_values_only() {
    let mut rig = Rig::new(false);
    rig.coordinator.submit(RAW, text(&[(TextField::Title, &["T"])]));
    assert!(!rig.coordinator.is_known(RAW));
    assert_eq!(rig.coordinator.value(RAW).text, None);
    assert!(rig.settle().1.is_empty());
    assert!(!rig.coordinator.is_known(RAW));

    rig.coordinator.request_read(RAW);
    rig.settle();
    assert!(rig.coordinator.is_known(RAW));
    rig.coordinator.submit(RAW, text(&[(TextField::City, &["Hue"])]));
    let shown = rig.coordinator.value(RAW);
    assert_eq!(held(&shown, TextField::Title), ["T"]);
    assert_eq!(held(&shown, TextField::City), ["Hue"]);

    rig.coordinator
        .submit(RAW, text(&[(TextField::Title, &[]), (TextField::City, &[])]));
    assert_eq!(rig.coordinator.value(RAW).text, None);
    assert!(rig.settle().1.is_empty());
    assert_eq!(rig.coordinator.value(RAW).text, None);
}

#[test]
fn a_saved_rating_of_a_photo_not_read_does_not_make_its_texts_or_words_known() {
    let mut rig = Rig::new(false);
    rig.disk.add_file(SIDECAR, &sidecar_holding(&["x"]));
    rig.coordinator
        .submit(RAW, XmpChange::Rating(Rating::new(3).expect("rating")));
    assert!(rig.settle().1.is_empty());
    assert_eq!(rig.coordinator.value(RAW).rating, Rating::new(3));
    assert!(!rig.coordinator.is_known(RAW));

    rig.coordinator.submit(RAW, text(&[(TextField::Title, &["T"])]));
    rig.coordinator.submit(RAW, add(&["k"]));
    let waiting = rig.coordinator.value(RAW);
    assert_eq!(waiting.text, None);
    assert!(waiting.keywords.is_empty());
    assert!(rig.settle().1.is_empty());
    let saved = rig.coordinator.value(RAW);
    assert_eq!(saved.text, None);
    assert!(saved.keywords.is_empty());

    rig.coordinator.request_read(RAW);
    rig.settle();
    assert!(rig.coordinator.is_known(RAW));
    assert_eq!(held(&rig.coordinator.value(RAW), TextField::Title), ["T"]);
    assert_eq!(rig.coordinator.value(RAW).keywords.to_vec(), ["x", "k"]);
}

#[test]
fn one_undo_of_a_batch_gives_each_photo_its_own_old_text() {
    let mut rig = Rig::new(false);
    let photos = [r"C:\photos\1.cr3", r"C:\photos\2.cr3"];
    for photo in photos {
        rig.disk.add_file(photo, b"raw");
    }
    rig.coordinator.submit(photos[0], text(&[(TextField::City, &["Old"])]));
    assert!(rig.settle().1.is_empty());

    let batch: Vec<BatchChange> = photos
        .iter()
        .map(|photo| BatchChange {
            photo: (*photo).to_owned(),
            jpeg: None,
        })
        .collect();
    rig.coordinator
        .submit_batch(&batch, &text(&[(TextField::City, &["New"])]), 1);
    assert!(rig.settle().1.is_empty());
    assert_eq!(held(&rig.values(r"C:\photos\2.xmp"), TextField::City), ["New"]);

    let records = rig.coordinator.take_undo_batch().expect("a batch");
    rig.coordinator.submit_undo_batch(&records);
    assert!(rig.settle().1.is_empty());
    assert_eq!(held(&rig.values(r"C:\photos\1.xmp"), TextField::City), ["Old"]);
    assert_eq!(rig.values(r"C:\photos\2.xmp").text, None);
}

#[test]
fn a_sidecar_that_a_rating_creates_keeps_the_creator_of_the_jpeg() {
    let mut rig = Rig::new(true);
    let creator = text(&[(TextField::Creator, &["An"])]);
    let holding = patch_jpeg(&jpeg(), &creator, &LabelNames::default(), DATE)
        .expect("patch")
        .expect("a change");
    rig.disk.add_file(PAIR_JPEG, &holding);
    let rating = XmpChange::Rating(Rating::new(3).expect("rating"));
    rig.coordinator.submit_to(RAW, rating, 0, Some(PAIR_JPEG));
    assert!(rig.settle().1.is_empty());
    assert_eq!(held(&rig.values(SIDECAR), TextField::Creator), ["An"]);

    rig.undo();
    assert_eq!(held(&rig.values(SIDECAR), TextField::Creator), ["An"]);
}

#[test]
fn a_text_written_again_after_the_jpeg_failed_is_undone_in_both_places() {
    let mut rig = Rig::new(true);
    // The JPEG has the city already and the sidecar does not, so the two places write different fields.
    let city = text(&[(TextField::City, &["Hue"])]);
    let holding = patch_jpeg(&jpeg(), &city, &LabelNames::default(), DATE)
        .expect("patch")
        .expect("a change");
    rig.disk.add_file(PAIR_JPEG, &holding);
    rig.disk.add_file(SIDECAR, &sidecar_holding(&["x"]));
    lock(&rig.replacer.read_only).insert(PathBuf::from(PAIR_JPEG));
    let title = text(&[(TextField::Title, &["T"]), (TextField::City, &["Hue"])]);
    rig.coordinator.submit_to(RAW, title.clone(), 0, Some(PAIR_JPEG));
    let (_, failed) = rig.settle();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(
        failed[0].message("en").starts_with("Photo information of a.cr3"),
        "{}",
        failed[0].message("en")
    );

    lock(&rig.replacer.read_only).clear();
    rig.coordinator.submit_to(RAW, title, 0, Some(PAIR_JPEG));
    assert!(rig.settle().1.is_empty());
    rig.undo();
    assert_eq!(rig.values(SIDECAR).text, None);
    let shown = read_jpeg_xmp(rig.disk.as_ref(), PAIR_JPEG, &LabelNames::default()).expect("jpeg");
    assert!(held(&shown, TextField::Title).is_empty());
    assert_eq!(held(&shown, TextField::City), ["Hue"]);
}

#[test]
fn the_questions_of_a_batch_of_texts_name_the_fields() {
    let undo = "\n\nCtrl+Z takes it back while the app stays open.";
    let set = text(&[(TextField::Title, &["T"])]);
    let removal = text(&[(TextField::City, &[]), (TextField::Country, &[])]);
    let both = text(&[(TextField::Title, &["T"]), (TextField::City, &[])]);
    let confirm = |change: &XmpChange| batch_rating_texts::confirm("en", change, 3, 0, false);
    assert_eq!(
        confirm(&set),
        format!("Set title on 3 photos? Existing values are replaced.{undo}")
    );
    assert_eq!(confirm(&removal), format!("Remove city, country from 3 photos?{undo}"));
    assert_eq!(
        confirm(&both),
        format!("Set title on 3 photos? Existing values are replaced.\nRemoved: city.{undo}")
    );
    assert_eq!(
        batch_rating_texts::confirm("vi", &set, 3, 0, true),
        "Đặt tiêu đề cho 3 ảnh? Giá trị đang có sẽ bị thay.\nKhi đang tắt ghi vào tệp JPEG, tệp JPEG không có RAW \
         đi kèm không nhận được thay đổi này.\n\nCtrl+Z hoàn tác được khi ứng dụng còn mở."
    );
    assert_eq!(batch_rating_texts::title("en", &set), "Change photo information");
    assert_eq!(batch_rating_texts::title("vi", &set), "Đổi thông tin ảnh");
    assert_eq!(batch_rating_texts::undo_title("en", &set), "Undo photo information");
    assert_eq!(batch_rating_texts::undo_title("vi", &set), "Hoàn tác thông tin ảnh");
}

/// `set`, each field of `conditions` written only over the value given there.
fn only_if(set: &[(TextField, &[&str])], conditions: &[(TextField, &[&str])]) -> XmpChange {
    let XmpChange::Text(mut edit) = text(set) else {
        unreachable!("a text")
    };
    let XmpChange::Text(conditions) = text(conditions) else {
        unreachable!("a text")
    };
    edit.only_if = conditions.set;
    XmpChange::Text(edit)
}

fn sidecar_titled(title: &str) -> Vec<u8> {
    let set = text(&[(TextField::Title, &[title])]);
    patch(&sidecar_holding(&["x"]), &set, &LabelNames::default(), DATE)
        .expect("patch")
        .expect("a change")
}

fn jpeg_titled(title: &str) -> Vec<u8> {
    let set = text(&[(TextField::Title, &[title])]);
    patch_jpeg(&jpeg(), &set, &LabelNames::default(), DATE)
        .expect("patch")
        .expect("a change")
}

const NONE: &[&str] = &[];

#[test]
fn each_place_checks_its_own_value_and_one_kept_is_still_a_success() {
    let mut rig = Rig::new(true);
    rig.disk.add_file(SIDECAR, &sidecar_titled("S"));
    let jpeg = jpeg_titled("J");
    rig.disk.add_file(PAIR_JPEG, &jpeg);
    let change = only_if(&[(TextField::Title, &["N"])], &[(TextField::Title, &["S"])]);

    rig.coordinator.submit_to(RAW, change, 0, Some(PAIR_JPEG));
    let (_, failed) = rig.settle();

    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!(held(&rig.values(SIDECAR), TextField::Title), ["N"]);
    assert_eq!(rig.disk.file_content(PAIR_JPEG).expect("jpeg"), jpeg);
    rig.undo();
    assert_eq!(held(&rig.values(SIDECAR), TextField::Title), ["S"]);
    assert_eq!(rig.disk.file_content(PAIR_JPEG).expect("jpeg"), jpeg);
}

#[test]
fn a_change_kept_in_every_place_is_told_as_held_back_and_offers_no_undo() {
    let mut rig = Rig::new(true);
    let sidecar = sidecar_titled("S");
    let jpeg = jpeg_titled("J");
    rig.disk.add_file(SIDECAR, &sidecar);
    rig.disk.add_file(PAIR_JPEG, &jpeg);
    let change = only_if(&[(TextField::Title, &["N"])], &[(TextField::Title, NONE)]);

    rig.coordinator.submit_to(RAW, change, 0, Some(PAIR_JPEG));
    let (_, failed) = rig.settle();

    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].held_back(), "{failed:?}");
    assert_eq!(rig.disk.file_content(SIDECAR).expect("sidecar"), sidecar);
    assert_eq!(rig.disk.file_content(PAIR_JPEG).expect("jpeg"), jpeg);
    assert!(rig.coordinator.take_undo().is_none());
}

#[test]
fn a_value_kept_in_one_place_does_not_hide_the_failure_of_the_other() {
    let mut rig = Rig::new(true);
    rig.disk.add_file(SIDECAR, &sidecar_titled("S"));
    lock(&rig.replacer.read_only).insert(PathBuf::from(PAIR_JPEG));
    let change = only_if(&[(TextField::Title, &["N"])], &[(TextField::Title, NONE)]);

    rig.coordinator.submit_to(RAW, change, 0, Some(PAIR_JPEG));
    let (_, failed) = rig.settle();

    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(!failed[0].held_back(), "{failed:?}");
    assert!(
        matches!(
            &failed[0].failure,
            MetadataFailure::InJpeg(cause) if matches!(**cause, MetadataFailure::Sidecar(SidecarError::ReadOnly))
        ),
        "{failed:?}"
    );
}

#[test]
fn a_waiting_value_is_not_shown_over_one_its_condition_keeps() {
    let mut rig = Rig::new(false);
    rig.disk.add_file(SIDECAR, &sidecar_titled("S"));
    rig.coordinator.request_read(RAW);
    rig.settle();
    let change = only_if(
        &[(TextField::Title, &["N"]), (TextField::City, &["Hue"])],
        &[(TextField::Title, NONE), (TextField::City, NONE)],
    );

    rig.coordinator.submit(RAW, change);

    let waiting = rig.coordinator.value(RAW);
    assert_eq!(held(&waiting, TextField::Title), ["S"]);
    assert_eq!(held(&waiting, TextField::City), ["Hue"]);
    assert!(rig.settle().1.is_empty());
    let saved = rig.coordinator.value(RAW);
    assert_eq!(held(&saved, TextField::Title), ["S"]);
    assert_eq!(held(&saved, TextField::City), ["Hue"]);
}

#[test]
fn a_field_that_was_held_back_is_not_learned() {
    let mut rig = Rig::new(false);
    rig.coordinator.request_read(RAW);
    rig.settle();
    // Saved by another program after the read.
    rig.disk.add_file(SIDECAR, &sidecar_titled("Theirs"));
    let change = only_if(
        &[(TextField::Title, &["Mine"]), (TextField::City, &["Hue"])],
        &[(TextField::Title, NONE), (TextField::City, NONE)],
    );

    rig.coordinator.submit(RAW, change);
    assert!(rig.settle().1.is_empty());

    let known = rig.coordinator.value(RAW);
    assert!(held(&known, TextField::Title).is_empty());
    assert_eq!(held(&known, TextField::City), ["Hue"]);
}

#[test]
fn a_held_back_change_drops_the_known_values() {
    let mut rig = Rig::new(false);
    rig.coordinator.request_read(RAW);
    rig.settle();
    rig.disk.add_file(SIDECAR, &sidecar_titled("Theirs"));
    let change = only_if(&[(TextField::Title, &["Mine"])], &[(TextField::Title, NONE)]);

    rig.coordinator.submit(RAW, change);
    let (_, failed) = rig.settle();

    assert!(failed.iter().all(NotSaved::held_back), "{failed:?}");
    assert_eq!(failed.len(), 1);
    assert!(!rig.coordinator.is_known(RAW));
    assert_eq!(rig.coordinator.value(RAW).text, None);
}

/// A JPEG with the caption "Mine" and two ratings that contradict each other, so only its texts can be read.
fn jpeg_captioned_with_odd_ratings() -> Vec<u8> {
    let packet = concat!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">"#,
        r#"<rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/" "#,
        r#"xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="1">"#,
        r#"<dc:description><rdf:Alt><rdf:li xml:lang="x-default">Mine</rdf:li></rdf:Alt></dc:description>"#,
        r#"</rdf:Description><rdf:Description xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="2"/>"#,
        "</rdf:RDF></x:xmpmeta>"
    );
    let header = b"http://ns.adobe.com/xap/1.0/\0";
    let length = u16::try_from(2 + header.len() + packet.len()).expect("one segment");
    let plain = jpeg();
    [
        &plain[..2],
        &[0xFF, 0xE1],
        &length.to_be_bytes(),
        header,
        packet.as_bytes(),
        &plain[2..],
    ]
    .concat()
}

#[test]
fn a_new_sidecar_does_not_hide_a_text_of_a_jpeg_whose_ratings_are_refused() {
    let mut rig = Rig::new(true);
    let jpeg = jpeg_captioned_with_odd_ratings();
    rig.disk.add_file(PAIR_JPEG, &jpeg);
    let change = only_if(&[(TextField::Caption, &["AI"])], &[(TextField::Caption, NONE)]);

    rig.coordinator.submit_to(RAW, change, 0, Some(PAIR_JPEG));
    let (_, failed) = rig.settle();

    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(
        matches!(failed[0].failure, MetadataFailure::Sidecar(SidecarError::Io(_))),
        "{failed:?}"
    );
    assert_eq!(rig.disk.file_content(SIDECAR), None);
    assert_eq!(rig.disk.file_content(PAIR_JPEG).expect("jpeg"), jpeg);
}

#[test]
fn a_conditioned_removal_without_a_sidecar_is_decided_by_the_jpeg() {
    let set = text(&[(TextField::Caption, &["y"])]);
    let captioned = patch_jpeg(&jpeg(), &set, &LabelNames::default(), DATE)
        .expect("patch")
        .expect("a change");
    let mut rig = Rig::new(true);
    rig.disk.add_file(PAIR_JPEG, &captioned);

    let kept = only_if(&[(TextField::Caption, NONE)], &[(TextField::Caption, &["x"])]);
    rig.coordinator.submit_to(RAW, kept, 0, Some(PAIR_JPEG));
    let (_, failed) = rig.settle();

    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].held_back(), "{failed:?}");
    assert_eq!(rig.disk.file_content(PAIR_JPEG).expect("jpeg"), captioned);

    let removed = only_if(&[(TextField::Caption, NONE)], &[(TextField::Caption, &["y"])]);
    rig.coordinator.submit_to(RAW, removed, 0, Some(PAIR_JPEG));
    let (_, failed) = rig.settle();

    assert!(failed.is_empty(), "{failed:?}");
    assert_ne!(rig.disk.file_content(PAIR_JPEG).expect("jpeg"), captioned);
    assert_eq!(rig.disk.file_content(SIDECAR), None);
}

// ---- conditional texts over a field that only the JPEG holds -----------------------------------------------------------------

/// A rig with writing into JPEG files off and the title "J" inside the JPEG.
fn titled_rig(sidecar: Option<&[u8]>) -> Rig {
    let rig = Rig::new(false);
    rig.disk.add_file(PAIR_JPEG, &jpeg_titled("J"));
    if let Some(sidecar) = sidecar {
        rig.disk.add_file(SIDECAR, sidecar);
    }
    rig
}

fn retitle(wanted: &str, over: &[&str]) -> XmpChange {
    only_if(&[(TextField::Title, &[wanted])], &[(TextField::Title, over)])
}

fn assert_kept(rig: &mut Rig, change: XmpChange) {
    let sidecar = rig.disk.file_content(SIDECAR);
    rig.coordinator.submit(RAW, change);
    let (_, failed) = rig.settle();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].held_back(), "{failed:?}");
    assert_eq!(rig.disk.file_content(SIDECAR), sidecar);
}

fn assert_titled(rig: &mut Rig, change: XmpChange, title: &str) {
    rig.coordinator.submit(RAW, change);
    let (_, failed) = rig.settle();
    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!(held(&rig.values(SIDECAR), TextField::Title), [title]);
}

#[test]
fn a_text_only_the_jpeg_holds_is_written_over_only_when_it_is_named_or_wanted() {
    for sidecar in [None, Some(sidecar_holding(&["x"]))] {
        let mut rig = titled_rig(sidecar.as_deref());
        assert_kept(&mut rig, retitle("N", NONE));
        assert_kept(&mut rig, retitle("N", &["Other"]));
        assert_titled(&mut rig, retitle("N", &["J"]), "N");

        let mut rig = titled_rig(sidecar.as_deref());
        assert_titled(&mut rig, retitle("J", NONE), "J");
    }
}

#[test]
fn a_field_left_out_for_the_jpeg_does_not_stop_the_others() {
    let mut rig = titled_rig(None);
    let change = only_if(
        &[(TextField::Title, &["N"]), (TextField::City, &["Hue"])],
        &[(TextField::Title, NONE), (TextField::City, NONE)],
    );

    rig.coordinator.submit(RAW, change.clone());
    let (_, failed) = rig.settle();

    assert!(failed.is_empty(), "{failed:?}");
    let values = rig.values(SIDECAR);
    assert!(held(&values, TextField::Title).is_empty());
    assert_eq!(held(&values, TextField::City), ["Hue"]);
    // Nothing else is left to change.
    assert_kept(&mut rig, change);
}

#[test]
fn a_jpeg_that_cannot_be_read_holds_the_text_back() {
    let mut refused = Rig::new(false);
    refused.disk.add_file(PAIR_JPEG, &jpeg_captioned_with_odd_ratings());
    assert_kept(&mut refused, retitle("N", NONE));

    let mut unreadable = titled_rig(None);
    unreadable
        .disk
        .fail(FsOp::OpenRead, PAIR_JPEG, io::ErrorKind::PermissionDenied);
    assert_kept(&mut unreadable, retitle("N", &["J"]));
}

#[test]
fn a_jpeg_that_is_gone_shows_no_text() {
    let mut rig = titled_rig(None);
    rig.disk.delete(Path::new(PAIR_JPEG)).expect("delete");
    assert_titled(&mut rig, retitle("N", NONE), "N");
}

#[test]
fn a_change_without_conditions_does_not_open_the_jpeg() {
    let mut rig = titled_rig(None);
    rig.disk
        .fail_times(FsOp::OpenRead, PAIR_JPEG, io::ErrorKind::PermissionDenied, 1);
    rig.coordinator.submit(RAW, text(&[(TextField::City, &["Hue"])]));
    assert!(rig.settle().1.is_empty());
    assert_eq!(held(&rig.values(SIDECAR), TextField::City), ["Hue"]);
    // The one fault is still there: the JPEG was not opened.
    assert_kept(&mut rig, retitle("N", &["J"]));
}

#[test]
fn a_seeded_sidecar_is_written_over_the_named_text_of_the_jpeg() {
    let mut rig = Rig::new(true);
    rig.disk.add_file(PAIR_JPEG, &jpeg_titled("J"));

    rig.coordinator.submit_to(RAW, retitle("N", &["J"]), 0, Some(PAIR_JPEG));
    let (_, failed) = rig.settle();

    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!(held(&rig.values(SIDECAR), TextField::Title), ["N"]);
    let inside = read_jpeg_xmp(rig.disk.as_ref(), PAIR_JPEG, &LabelNames::default()).expect("jpeg");
    assert_eq!(held(&inside, TextField::Title), ["N"]);
}

#[test]
fn with_the_jpeg_switch_on_a_sidecar_that_lacks_the_field_does_not_hide_the_jpeg_text() {
    let mut rig = Rig::new(true);
    let (sidecar, jpeg) = (sidecar_holding(&["x"]), jpeg_titled("J"));
    rig.disk.add_file(SIDECAR, &sidecar);
    rig.disk.add_file(PAIR_JPEG, &jpeg);

    rig.coordinator.submit_to(RAW, retitle("N", NONE), 0, Some(PAIR_JPEG));
    let (_, failed) = rig.settle();

    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].held_back(), "{failed:?}");
    assert_eq!(rig.disk.file_content(SIDECAR).expect("sidecar"), sidecar);
    assert_eq!(rig.disk.file_content(PAIR_JPEG).expect("jpeg"), jpeg);

    rig.coordinator.submit_to(RAW, retitle("N", &["J"]), 0, Some(PAIR_JPEG));
    let (_, failed) = rig.settle();

    assert!(failed.is_empty(), "{failed:?}");
    let inside = |rig: &Rig| read_jpeg_xmp(rig.disk.as_ref(), PAIR_JPEG, &LabelNames::default()).expect("jpeg");
    assert_eq!(held(&rig.values(SIDECAR), TextField::Title), ["N"]);
    assert_eq!(held(&inside(&rig), TextField::Title), ["N"]);

    rig.undo();
    assert!(held(&rig.values(SIDECAR), TextField::Title).is_empty());
    assert_eq!(held(&inside(&rig), TextField::Title), ["J"]);
}

#[test]
fn a_lone_jpeg_is_still_judged_by_its_own_bytes() {
    const LONE: &str = r"C:\photos\lone.jpg";
    let mut rig = Rig::new(true);
    let bytes = jpeg_titled("J");
    rig.disk.add_file(LONE, &bytes);

    rig.coordinator.submit_to(LONE, retitle("N", NONE), 0, Some(LONE));
    let (_, failed) = rig.settle();

    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].held_back(), "{failed:?}");
    assert_eq!(rig.disk.file_content(LONE).expect("jpeg"), bytes);
}

#[test]
fn a_jpeg_that_is_only_in_the_cloud_is_not_opened() {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(RAW, b"raw");
    disk.add_file(PAIR_JPEG, &jpeg());
    disk.add_file(SETTINGS, br#"{"ratingEnabled":true}"#);
    let replacer = Arc::new(Replacer {
        disk: disk.clone(),
        read_only: Mutex::new(HashSet::new()),
    });
    let writer = SettingsMetadataWriter::new(
        disk.clone(),
        replacer,
        Arc::new(SystemClock),
        SETTINGS.into(),
        r"C:\data\xmp-backup".into(),
    )
    .with_cloud_check(|path| path.extension().is_some_and(|extension| extension == "jpg"));

    let result = writer.write(RAW, &retitle("N", NONE), None);

    assert!(
        matches!(result, Err(MetadataFailure::Sidecar(SidecarError::HeldBack))),
        "{result:?}"
    );
    assert_eq!(disk.file_content(SIDECAR), None);
}

#[test]
fn a_cloud_jpeg_that_gets_the_write_is_read_for_the_sidecar_too() {
    let mut rig = Rig::with_cloud_check(true, |path| {
        path.extension().is_some_and(|extension| extension == "jpg")
    });
    rig.disk.add_file(SIDECAR, &sidecar_holding(&["x"]));

    rig.coordinator.submit_to(RAW, retitle("N", NONE), 0, Some(PAIR_JPEG));
    let (_, failed) = rig.settle();

    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!(held(&rig.values(SIDECAR), TextField::Title), ["N"]);
    let inside = read_jpeg_xmp(rig.disk.as_ref(), PAIR_JPEG, &LabelNames::default()).expect("jpeg");
    assert_eq!(held(&inside, TextField::Title), ["N"]);
}
