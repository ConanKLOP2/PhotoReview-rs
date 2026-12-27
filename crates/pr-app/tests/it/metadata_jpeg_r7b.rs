//! R7b: the JPEG switch of the rating writer, its coordinator and the view model. Rust-only, no C# counterpart. The
//! JPEGs are synthetic: the segment structure is real, the image data is one byte.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::metadata::{
    MetadataCoordinator, MetadataEvent, MetadataFailure, MetadataWriter, NotSaved, Place, RatingStore,
    SettingsMetadataWriter, SettingsRequest, SidecarOnlyFailure, shown_photo_values,
};
use pr_app::localization::feature_texts::{FeatureText, text_for};
use pr_app::overlay::tools_menu;
use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::metadata::{
    Flag, KeywordEdit, Label, LabelNames, Rating, Replaced, SettingsBlock, SettingsExpected, SidecarError,
    TargetRefusal, TextEdit, TextField, ToneSettings, XmpChange, patch_jpeg, read_jpeg_xmp, read_photo_xmp,
};
use pr_core::settings::metadata_settings::MetadataSettings;
use pr_test_support::{FakeFileSystem, FsOp, HookFileSystem, TempRoot};

use crate::support;
use support::main_env::{EnvOptions, MainEnv, ManualRunner};
use support::preview_fakes::lock;

const RAW: &str = r"C:\photos\a.cr3";
const PAIR_JPEG: &str = r"C:\photos\a.jpg";
const PAIR_SIDECAR: &str = r"C:\photos\a.xmp";
const LONE: &str = r"C:\photos\b.jpg";
const SETTINGS: &str = r"C:\data\metadata-settings.json";

fn segment(code: u8, payload: &[u8]) -> Vec<u8> {
    let length = u16::try_from(payload.len() + 2).expect("short segment");
    [&[0xFF, code][..], &length.to_be_bytes(), payload].concat()
}

fn jpeg() -> Vec<u8> {
    [
        vec![0xFF, 0xD8],
        segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]),
        segment(0xDA, &[1, 1, 0, 0, 63, 0]),
        vec![7, 0xFF, 0xD9],
    ]
    .concat()
}

fn stars(value: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(value).expect("stars"))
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
    writer: Arc<SettingsMetadataWriter>,
    coordinator: MetadataCoordinator,
    runner: Arc<ManualRunner>,
    events: Arc<Mutex<Vec<MetadataEvent>>>,
}

impl Rig {
    fn new(jpeg_on: bool) -> Self {
        let disk = Arc::new(FakeFileSystem::new());
        Self::over(jpeg_on, disk.clone(), disk, None)
    }

    /// `file_system` is what the writer sees of `disk`; `lock` is its lock file.
    fn over(
        jpeg_on: bool,
        disk: Arc<FakeFileSystem>,
        file_system: Arc<dyn FileSystem>,
        lock_file: Option<PathBuf>,
    ) -> Self {
        disk.add_file(RAW, b"raw");
        disk.add_file(PAIR_JPEG, &jpeg());
        disk.add_file(LONE, &jpeg());
        let settings = format!(r#"{{"ratingEnabled":true,"jpegXmp":{jpeg_on}}}"#);
        disk.add_file(SETTINGS, settings.as_bytes());
        let replacer = Arc::new(Replacer {
            disk: disk.clone(),
            read_only: Mutex::new(HashSet::new()),
        });
        let mut writer = SettingsMetadataWriter::new(
            file_system,
            replacer.clone(),
            Arc::new(SystemClock),
            SETTINGS.into(),
            r"C:\data\xmp-backup".into(),
        );
        if let Some(path) = lock_file {
            writer = writer.with_lock(path);
        }
        let writer = Arc::new(writer);
        let runner = ManualRunner::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let coordinator =
            MetadataCoordinator::new(writer.clone(), runner.clone(), move |event| lock(&sink).push(event));
        Self {
            disk,
            replacer,
            writer,
            coordinator,
            runner,
            events,
        }
    }

    fn settle(&mut self) -> Vec<NotSaved> {
        self.runner.run_all();
        let events: Vec<MetadataEvent> = lock(&self.events).drain(..).collect();
        events
            .into_iter()
            .filter_map(|event| self.coordinator.complete(event))
            .collect()
    }

    fn rate(&mut self, photo: &str, value: u8, jpeg: Option<&str>) -> Vec<NotSaved> {
        self.coordinator.submit_to(photo, stars(value), 0, jpeg);
        self.settle()
    }

    fn undo(&mut self) -> Vec<NotSaved> {
        let record = self.coordinator.take_undo().expect("record").restorable();
        let previous = record.previous.clone().expect("previous");
        self.coordinator.submit_undo(&record, previous);
        self.settle()
    }

    fn sidecar_stars(&self) -> Option<u8> {
        read_photo_xmp(self.disk.as_ref(), RAW, &LabelNames::default())
            .expect("sidecar")
            .rating
            .map(Rating::stars)
    }

    fn jpeg_stars(&self, photo: &str) -> Option<u8> {
        read_jpeg_xmp(self.disk.as_ref(), photo, &LabelNames::default())
            .expect("jpeg")
            .rating
            .map(Rating::stars)
    }

    fn bytes(&self, photo: &str) -> Vec<u8> {
        self.disk.file_content(photo).expect("file")
    }

    fn set_read_only(&self, path: &str, read_only: bool) {
        let mut all = lock(&self.replacer.read_only);
        if read_only {
            all.insert(path.into());
        } else {
            all.remove(Path::new(path));
        }
    }
}

#[test]
fn with_the_switch_off_no_photo_file_is_touched_and_a_lone_jpeg_is_refused() {
    // The window still believes the switch is on: another one turned it off, so the skipped JPEG is told.
    let mut rig = Rig::new(false);
    let skipped = rig.rate(RAW, 4, Some(PAIR_JPEG));
    assert!(
        matches!(
            &skipped[0].failure,
            MetadataFailure::Partly { saved: Place::Sidecar, cause }
                if matches!(**cause, MetadataFailure::JpegSwitchedOff)
        ),
        "{skipped:?}"
    );
    assert_eq!(rig.sidecar_stars(), Some(4));
    assert_eq!(rig.bytes(PAIR_JPEG), jpeg());

    let failed = rig.rate(LONE, 2, Some(LONE));
    assert!(
        matches!(failed[0].failure, MetadataFailure::Refused(TargetRefusal::LoneJpeg)),
        "{failed:?}"
    );
    assert_eq!(rig.bytes(LONE), jpeg());
}

#[test]
fn with_the_switch_on_a_pair_gets_both_places_and_one_undo_takes_both_back() {
    let mut rig = Rig::new(true);
    assert!(rig.rate(RAW, 4, Some(PAIR_JPEG)).is_empty());
    assert_eq!((rig.sidecar_stars(), rig.jpeg_stars(PAIR_JPEG)), (Some(4), Some(4)));

    assert!(rig.undo().is_empty());
    assert_eq!((rig.sidecar_stars(), rig.jpeg_stars(PAIR_JPEG)), (Some(0), Some(0)));
}

#[test]
fn with_the_switch_on_a_lone_jpeg_is_written_and_reports_its_new_stat() {
    let mut rig = Rig::new(true);
    rig.coordinator.submit_to(LONE, stars(3), 0, Some(LONE));
    rig.runner.run_all();
    let events: Vec<MetadataEvent> = lock(&rig.events).drain(..).collect();
    let rewritten = events[0].rewritten().cloned().expect("rewritten");
    assert_eq!(rewritten.path, LONE);
    assert_eq!(Some(rewritten.after), rig.disk.peek_stat(LONE));
    assert_ne!(rewritten.before.length, rewritten.after.length);
    assert_eq!(rig.jpeg_stars(LONE), Some(3));
}

#[test]
fn a_switch_off_in_this_window_skips_the_jpeg_without_a_word() {
    let mut rig = Rig::new(true);
    rig.writer.announce_jpeg(false);
    assert!(rig.rate(RAW, 4, Some(PAIR_JPEG)).is_empty());
    assert_eq!(rig.sidecar_stars(), Some(4));
    assert_eq!(rig.bytes(PAIR_JPEG), jpeg());
}

#[test]
fn a_lone_jpeg_renamed_while_its_rating_waits_is_recorded_under_its_new_name() {
    const RENAMED: &str = r"C:\photos\x.jpg";
    let mut rig = Rig::new(true);
    rig.coordinator.hold_all();
    rig.coordinator.submit_to(LONE, stars(3), 0, Some(LONE));
    rig.disk.move_file(Path::new(LONE), Path::new(RENAMED)).expect("rename");
    let mut renames = PathKeyMap::new();
    renames.insert(LONE.to_owned(), RENAMED.to_owned());
    rig.coordinator.retarget(&renames);
    rig.coordinator.release();
    assert!(rig.settle().is_empty());

    assert_eq!(rig.jpeg_stars(RENAMED), Some(3));
    assert_eq!(rig.coordinator.value(RENAMED).rating.map(Rating::stars), Some(3));
    assert_eq!(rig.coordinator.value(LONE).rating, None);
    assert_eq!(rig.coordinator.take_undo().expect("record").photo, RENAMED);
}

#[test]
fn a_jpeg_that_fails_is_said_and_the_next_press_completes_the_undo_record() {
    let mut rig = Rig::new(true);
    rig.set_read_only(PAIR_JPEG, true);
    let failed = rig.rate(RAW, 4, Some(PAIR_JPEG));
    assert!(
        matches!(
            &failed[0].failure,
            MetadataFailure::Partly { saved: Place::Sidecar, cause }
                if matches!(**cause, MetadataFailure::Sidecar(SidecarError::ReadOnly))
        ),
        "{failed:?}"
    );
    let message = failed[0].message("en");
    assert!(message.contains("only in the .xmp file"), "{message}");
    assert!(
        message.ends_with(&text_for("en", FeatureText::JpegReadOnly)),
        "{message}"
    );
    assert_eq!((rig.sidecar_stars(), rig.jpeg_stars(PAIR_JPEG)), (Some(4), None));

    // Pressed again: the sidecar already says so, the JPEG takes it now, and one Undo covers both.
    rig.set_read_only(PAIR_JPEG, false);
    assert!(rig.rate(RAW, 4, Some(PAIR_JPEG)).is_empty());
    assert!(rig.undo().is_empty());
    assert_eq!((rig.sidecar_stars(), rig.jpeg_stars(PAIR_JPEG)), (Some(0), Some(0)));
}

#[test]
fn a_sidecar_that_fails_leaves_the_shown_value_and_names_the_jpeg() {
    let mut rig = Rig::new(true);
    assert!(rig.rate(RAW, 1, None).is_empty());
    rig.set_read_only(PAIR_SIDECAR, true);
    let failed = rig.rate(RAW, 5, Some(PAIR_JPEG));
    assert!(
        matches!(failed[0].failure, MetadataFailure::Partly { saved: Place::Jpeg, .. }),
        "{failed:?}"
    );
    assert_eq!(rig.coordinator.value(RAW).rating.map(Rating::stars), Some(1));
    assert_eq!(rig.jpeg_stars(PAIR_JPEG), Some(5));
}

#[test]
fn an_undo_after_the_switch_went_off_takes_back_the_sidecar_only_and_says_why() {
    let mut rig = Rig::new(true);
    assert!(rig.rate(RAW, 4, Some(PAIR_JPEG)).is_empty());
    rig.writer.announce_jpeg(false);
    let failed = rig.undo();
    assert!(
        matches!(
            &failed[0].failure,
            MetadataFailure::Partly { saved: Place::Sidecar, cause }
                if matches!(**cause, MetadataFailure::JpegSwitchedOff)
        ),
        "{failed:?}"
    );
    assert_eq!((rig.sidecar_stars(), rig.jpeg_stars(PAIR_JPEG)), (Some(0), Some(4)));
}

#[test]
fn a_jpeg_without_a_sidecar_shows_its_own_value_only_with_the_switch_on() {
    let mut rig = Rig::new(true);
    assert!(rig.rate(LONE, 2, Some(LONE)).is_empty());
    let shown = |rig: &Rig| {
        rig.writer
            .read(LONE)
            .and_then(|values| values.rating)
            .map(Rating::stars)
    };
    rig.writer.announce_jpeg(false);
    assert_eq!(shown(&rig), None);
    rig.writer.announce_jpeg(true);
    assert_eq!(shown(&rig), Some(2));
}

#[test]
fn the_menu_entry_follows_both_switches() {
    let entry = tools_menu::jpeg_entry(false, true, "en");
    assert_eq!(entry.id, tools_menu::TOGGLE_JPEG_XMP);
    assert!(!entry.is_enabled && entry.is_checked);
    let entry = tools_menu::jpeg_entry(true, false, "vi");
    assert!(entry.is_enabled && !entry.is_checked);
    assert_eq!(entry.text, text_for("vi", FeatureText::JpegSwitch));
}

#[test]
fn an_undo_of_the_jpeg_alone_does_not_show_its_value_over_the_sidecar() {
    let mut rig = Rig::new(true);
    // Another program rated it: the sidecar says it already, so only the JPEG changes and only the JPEG goes back.
    rig.disk.add_file(
        PAIR_SIDECAR,
        br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="5"/></rdf:RDF></x:xmpmeta>"#,
    );
    assert!(rig.rate(RAW, 5, Some(PAIR_JPEG)).is_empty());
    let record = rig.coordinator.take_undo().expect("record");
    assert_eq!(record.jpeg_path(), Some(PAIR_JPEG));
    let previous = record.previous.clone().expect("previous");
    rig.coordinator.submit_undo(&record, previous);
    assert!(rig.settle().is_empty());

    assert_eq!((rig.sidecar_stars(), rig.jpeg_stars(PAIR_JPEG)), (Some(5), Some(0)));
    assert_eq!(rig.coordinator.value(RAW).rating, None, "unknown until it is read");
    rig.coordinator.request_read(RAW);
    assert!(rig.settle().is_empty());
    assert_eq!(rig.coordinator.value(RAW).rating.map(Rating::stars), Some(5));
}

#[test]
fn a_dng_shown_for_its_pair_says_that_only_the_jpeg_was_saved() {
    const DNG: &str = r"C:\photos\d.dng";
    const DNG_JPEG: &str = r"C:\photos\d.jpg";
    let mut rig = Rig::new(true);
    rig.disk.add_file(DNG, b"raw");
    rig.disk.add_file(DNG_JPEG, &jpeg());

    let failed = rig.rate(DNG, 5, Some(DNG_JPEG));

    assert!(
        matches!(
            &failed[0].failure,
            MetadataFailure::Partly { saved: Place::Jpeg, cause }
                if matches!(**cause, MetadataFailure::Refused(TargetRefusal::ReadOnlyFormat))
        ),
        "{failed:?}"
    );
    assert_eq!(rig.jpeg_stars(DNG_JPEG), Some(5));
    assert_eq!(rig.coordinator.value(DNG).rating, None);
    assert_eq!(rig.coordinator.value(DNG_JPEG).rating.map(Rating::stars), Some(5));
    assert!(rig.undo().is_empty());
    assert_eq!(rig.jpeg_stars(DNG_JPEG), Some(0));
}

#[test]
fn a_write_does_not_start_reading_jpegs_in_a_window_whose_switch_is_off() {
    // Another window switched it on: the file says so, this window never showed it.
    let mut rig = Rig::new(true);
    let rated = patch_jpeg(&jpeg(), &stars(3), &LabelNames::default(), "2030-01-01T00:00:00Z")
        .expect("patch")
        .expect("changed");
    rig.disk.add_file(LONE, &rated);

    assert!(rig.rate(RAW, 4, None).is_empty());

    assert_eq!(rig.writer.read(LONE).and_then(|values| values.rating), None);
}

// ---- sidecar-only writes of a second process ----------------------------------------------------------------------------------

fn adding(word: &str) -> XmpChange {
    XmpChange::Keywords(KeywordEdit::adding(vec![word.to_owned()]))
}

fn removing(word: &str) -> XmpChange {
    XmpChange::Keywords(KeywordEdit::removing(vec![word.to_owned()]))
}

fn creator(values: &[&str]) -> XmpChange {
    XmpChange::Text(TextEdit {
        set: vec![(
            TextField::Creator,
            values.iter().map(|value| (*value).to_owned()).collect(),
        )],
        only_if: Vec::new(),
    })
}

/// [`jpeg`] with these changes in its XMP.
fn jpeg_holding(changes: &[XmpChange]) -> Vec<u8> {
    changes.iter().fold(jpeg(), |bytes, change| {
        patch_jpeg(&bytes, change, &LabelNames::default(), "2030-01-01T00:00:00Z")
            .expect("patch")
            .expect("changed")
    })
}

/// Rating 4, the red label and two keywords.
fn rated_jpeg() -> Vec<u8> {
    jpeg_holding(&[
        stars(4),
        XmpChange::Label(Some(Label::Red)),
        adding("Sun"),
        adding("sea"),
    ])
}

/// A pair whose JPEG holds `bytes`, without a sidecar.
fn pair_holding(jpeg_on: bool, bytes: &[u8]) -> Rig {
    let rig = Rig::new(jpeg_on);
    rig.disk.add_file(PAIR_JPEG, bytes);
    rig
}

#[test]
fn a_sidecar_only_write_creates_a_sidecar_with_the_values_of_the_jpeg() {
    let rig = pair_holding(true, &rated_jpeg());

    let replaced = rig
        .writer
        .write_sidecar_only(RAW, &adding("new"), Some(PAIR_JPEG))
        .expect("written");

    assert!(!matches!(replaced, Replaced::Nothing), "{replaced:?}");
    let values = read_photo_xmp(rig.disk.as_ref(), RAW, &LabelNames::default()).expect("sidecar");
    assert_eq!(values.rating.map(Rating::stars), Some(4));
    assert_eq!(values.label, Some(Label::Red));
    assert_eq!(values.keywords.to_vec(), ["Sun", "sea", "new"]);
    assert_eq!(rig.bytes(PAIR_JPEG), rated_jpeg());
}

#[test]
fn a_sidecar_only_write_with_the_switch_off_takes_nothing_from_the_jpeg() {
    let rig = pair_holding(false, &rated_jpeg());
    // A switch chosen in this object is not the second process's: the file decides.
    rig.writer.announce_jpeg(true);

    rig.writer
        .write_sidecar_only(RAW, &adding("new"), Some(PAIR_JPEG))
        .expect("written");

    let values = read_photo_xmp(rig.disk.as_ref(), RAW, &LabelNames::default()).expect("sidecar");
    assert_eq!(values.rating, None);
    assert_eq!(values.label, None);
    assert_eq!(values.keywords.to_vec(), ["new"]);
    assert_eq!(rig.bytes(PAIR_JPEG), rated_jpeg());
}

#[test]
fn a_removal_of_a_value_held_only_in_the_jpeg_is_refused() {
    let bytes = jpeg_holding(&[
        stars(4),
        XmpChange::Flag(Flag::Picked),
        XmpChange::Label(Some(Label::Red)),
        adding("Sun"),
        creator(&["Ann"]),
    ]);
    let rig = pair_holding(true, &bytes);

    for change in [
        stars(0),
        XmpChange::Flag(Flag::Unflagged),
        XmpChange::Label(None),
        removing("SUN"),
        creator(&[]),
    ] {
        let result = rig.writer.write_sidecar_only(RAW, &change, Some(PAIR_JPEG));
        assert!(
            matches!(result, Err(SidecarOnlyFailure::ValueInJpeg)),
            "{change:?}: {result:?}"
        );
    }
    assert_eq!(rig.disk.file_content(PAIR_SIDECAR), None);
    assert_eq!(rig.bytes(PAIR_JPEG), bytes);
}

#[test]
fn a_removal_of_what_the_jpeg_does_not_show_writes_nothing() {
    let rig = pair_holding(true, &jpeg_holding(&[adding("Sun")]));

    for change in [
        stars(0),
        XmpChange::Flag(Flag::Unflagged),
        XmpChange::Label(None),
        removing("moon"),
        creator(&[]),
    ] {
        let result = rig.writer.write_sidecar_only(RAW, &change, Some(PAIR_JPEG));
        assert!(matches!(result, Ok(Replaced::Nothing)), "{change:?}: {result:?}");
    }
    assert_eq!(rig.disk.file_content(PAIR_SIDECAR), None);
}

#[test]
fn an_unrated_or_unflagged_value_in_the_jpeg_is_nothing_to_remove() {
    let bytes = jpeg_holding(&[
        stars(4),
        stars(0),
        XmpChange::Flag(Flag::Picked),
        XmpChange::Flag(Flag::Unflagged),
    ]);
    let rig = pair_holding(true, &bytes);
    let held = read_jpeg_xmp(rig.disk.as_ref(), PAIR_JPEG, &LabelNames::default()).expect("jpeg");
    assert_eq!((held.rating, held.flag), (Some(Rating::UNRATED), Some(Flag::Unflagged)));

    for change in [stars(0), XmpChange::Flag(Flag::Unflagged)] {
        let result = rig.writer.write_sidecar_only(RAW, &change, Some(PAIR_JPEG));
        assert!(matches!(result, Ok(Replaced::Nothing)), "{change:?}: {result:?}");
    }
    assert_eq!(rig.disk.file_content(PAIR_SIDECAR), None);
}

#[test]
fn a_text_removal_looks_at_the_fields_it_names() {
    let rig = pair_holding(true, &jpeg_holding(&[creator(&["Ann"])]));
    let clearing = |fields: &[TextField]| {
        let set = fields.iter().map(|&field| (field, Vec::new())).collect();
        rig.writer.write_sidecar_only(
            RAW,
            &XmpChange::Text(TextEdit {
                set,
                only_if: Vec::new(),
            }),
            Some(PAIR_JPEG),
        )
    };

    let other = clearing(&[TextField::Copyright]);
    assert!(matches!(other, Ok(Replaced::Nothing)), "{other:?}");
    let both = clearing(&[TextField::Copyright, TextField::Creator]);
    assert!(matches!(both, Err(SidecarOnlyFailure::ValueInJpeg)), "{both:?}");
    assert_eq!(rig.disk.file_content(PAIR_SIDECAR), None);
}

#[test]
fn a_condition_is_checked_against_what_only_the_jpeg_holds() {
    let rig = pair_holding(true, &jpeg_holding(&[creator(&["Ann"])]));
    let empty_only = |values: &[&str]| {
        let XmpChange::Text(mut edit) = creator(values) else {
            unreachable!("a text")
        };
        edit.only_if = vec![(TextField::Creator, Vec::new())];
        XmpChange::Text(edit)
    };

    // A new value and a removal: neither touches the creator of the JPEG.
    for change in [empty_only(&["Bo"]), empty_only(&[])] {
        let result = rig.writer.write_sidecar_only(RAW, &change, Some(PAIR_JPEG));
        assert!(
            matches!(
                result,
                Err(SidecarOnlyFailure::Metadata(MetadataFailure::Sidecar(
                    SidecarError::HeldBack
                )))
            ),
            "{result:?}"
        );
    }
    assert_eq!(rig.disk.file_content(PAIR_SIDECAR), None);
}

#[test]
fn a_raw_listed_apart_from_its_jpeg_still_takes_over_the_values() {
    let rig = pair_holding(true, &rated_jpeg());

    let removal = rig.writer.write_sidecar_only(RAW, &stars(0), None);
    assert!(matches!(removal, Err(SidecarOnlyFailure::ValueInJpeg)), "{removal:?}");

    rig.writer
        .write_sidecar_only(RAW, &adding("new"), None)
        .expect("written");

    let values = read_photo_xmp(rig.disk.as_ref(), RAW, &LabelNames::default()).expect("sidecar");
    assert_eq!(values.rating.map(Rating::stars), Some(4));
    assert_eq!(values.keywords.to_vec(), ["Sun", "sea", "new"]);
    assert_eq!(rig.bytes(PAIR_JPEG), rated_jpeg());
}

#[test]
fn a_folder_that_cannot_be_searched_for_the_jpeg_gets_no_sidecar() {
    let rig = pair_holding(true, &rated_jpeg());
    rig.disk
        .fail(FsOp::EnumerateFiles, r"C:\photos", io::ErrorKind::PermissionDenied);

    let result = rig.writer.write_sidecar_only(RAW, &stars(2), None);

    assert!(
        matches!(result, Err(SidecarOnlyFailure::Metadata(MetadataFailure::Folder(_)))),
        "{result:?}"
    );
    assert_eq!(rig.disk.file_content(PAIR_SIDECAR), None);
}

#[test]
fn a_sidecar_only_write_does_not_open_the_jpeg_when_the_sidecar_exists() {
    let rig = pair_holding(true, &rated_jpeg());
    rig.writer.write(RAW, &stars(5), None).expect("the sidecar");
    rig.disk
        .fail(FsOp::OpenRead, PAIR_JPEG, io::ErrorKind::PermissionDenied);

    rig.writer
        .write_sidecar_only(RAW, &adding("new"), Some(PAIR_JPEG))
        .expect("written");

    let values = read_photo_xmp(rig.disk.as_ref(), RAW, &LabelNames::default()).expect("sidecar");
    assert_eq!(values.rating.map(Rating::stars), Some(5));
    assert_eq!(values.keywords.to_vec(), ["new"]);
}

#[test]
fn a_jpeg_that_cannot_be_taken_over_gets_no_sidecar() {
    let unreadable = pair_holding(true, &rated_jpeg());
    unreadable
        .disk
        .fail(FsOp::OpenRead, PAIR_JPEG, io::ErrorKind::PermissionDenied);
    let result = unreadable.writer.write_sidecar_only(RAW, &stars(2), Some(PAIR_JPEG));
    assert!(
        matches!(
            &result,
            Err(SidecarOnlyFailure::JpegUnreadable(error)) if error.kind() == io::ErrorKind::PermissionDenied
        ),
        "{result:?}"
    );
    assert_eq!(unreadable.disk.file_content(PAIR_SIDECAR), None);

    // Keywords as an attribute are a shape that is not understood.
    let mut payload = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
    payload.extend_from_slice(
        br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/" dc:subject="word"/></rdf:RDF></x:xmpmeta>"#,
    );
    let plain = jpeg();
    let bytes = [&plain[..2], &segment(0xE1, &payload), &plain[2..]].concat();
    let refused = pair_holding(true, &bytes);
    let result = refused.writer.write_sidecar_only(RAW, &stars(2), Some(PAIR_JPEG));
    assert!(
        matches!(
            &result,
            Err(SidecarOnlyFailure::JpegUnreadable(error)) if error.kind() == io::ErrorKind::InvalidData
        ),
        "{result:?}"
    );
    assert_eq!(refused.disk.file_content(PAIR_SIDECAR), None);

    // XML that the parser refuses is not "nothing set".
    let payload = b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta";
    let bytes = [&plain[..2], &segment(0xE1, payload), &plain[2..]].concat();
    let broken = pair_holding(true, &bytes);
    let result = broken.writer.write_sidecar_only(RAW, &stars(2), Some(PAIR_JPEG));
    assert!(
        matches!(
            &result,
            Err(SidecarOnlyFailure::JpegUnreadable(error)) if error.kind() == io::ErrorKind::InvalidData
        ),
        "{result:?}"
    );
    assert_eq!(broken.disk.file_content(PAIR_SIDECAR), None);
}

#[test]
fn a_jpeg_that_is_gone_counts_as_one_without_values() {
    let rig = Rig::new(true);

    rig.writer
        .write_sidecar_only(RAW, &stars(2), Some(r"C:\photos\gone.jpg"))
        .expect("written");

    assert_eq!(rig.sidecar_stars(), Some(2));
}

#[test]
fn a_sidecar_only_write_is_refused_as_an_ordinary_write_is() {
    const DNG: &str = r"C:\photos\d.dng";
    let rig = Rig::new(true);
    rig.disk.add_file(DNG, b"raw");
    let refused = |photo: &str| rig.writer.write_sidecar_only(photo, &stars(2), Some(photo));

    let lone = refused(LONE);
    assert!(
        matches!(
            lone,
            Err(SidecarOnlyFailure::Metadata(MetadataFailure::Refused(
                TargetRefusal::LoneJpeg
            )))
        ),
        "{lone:?}"
    );
    assert_eq!(rig.bytes(LONE), jpeg());
    let dng = refused(DNG);
    assert!(
        matches!(
            dng,
            Err(SidecarOnlyFailure::Metadata(MetadataFailure::Refused(
                TargetRefusal::ReadOnlyFormat
            )))
        ),
        "{dng:?}"
    );

    rig.disk.add_file(SETTINGS, br#"{"ratingEnabled":false}"#);
    // Off in the file wins over a switch being saved by this object.
    rig.writer.announce(true);
    let off = refused(RAW);
    assert!(
        matches!(off, Err(SidecarOnlyFailure::Metadata(MetadataFailure::SwitchedOff))),
        "{off:?}"
    );

    rig.disk.add_file(SETTINGS, b"not json");
    let damaged = refused(RAW);
    assert!(
        matches!(
            damaged,
            Err(SidecarOnlyFailure::Metadata(MetadataFailure::SettingsNotUnderstood))
        ),
        "{damaged:?}"
    );
    assert_eq!(rig.disk.file_content(PAIR_SIDECAR), None);
}

#[test]
fn the_shown_values_come_from_the_sidecar_else_from_the_jpeg_with_the_switch_on() {
    let rig = Rig::new(true);
    rig.disk.add_file(LONE, &rated_jpeg());
    rig.disk.add_file(PAIR_JPEG, &rated_jpeg());
    let shown = |photo: &str, jpeg_xmp: bool| {
        let settings = MetadataSettings {
            jpeg_xmp,
            ..MetadataSettings::default()
        };
        shown_photo_values(rig.disk.as_ref(), photo, &settings)
            .expect("readable")
            .rating
            .map(Rating::stars)
    };

    assert_eq!(shown(LONE, true), Some(4));
    assert_eq!(shown(LONE, false), None);

    rig.writer
        .write_sidecar_only(RAW, &stars(5), None)
        .expect("the sidecar");
    assert_eq!(shown(PAIR_JPEG, true), Some(5));
}

// ---- the lock over a whole change ---------------------------------------------------------------------------------------------

/// A rig with a lock file that notes, at every read of the pair's JPEG, whether another process could take the lock.
/// Windows only: nothing excludes a second holder elsewhere.
#[cfg(windows)]
fn probed_rig(root: &TempRoot) -> (Rig, Arc<Mutex<Vec<bool>>>) {
    use std::os::windows::fs::OpenOptionsExt;

    let lock_file = root.join("metadata-write.lock");
    let disk = Arc::new(FakeFileSystem::new());
    let hooked = Arc::new(HookFileSystem::new(disk.clone()));
    let held: Arc<Mutex<Vec<bool>>> = Arc::default();
    let (sink, probed) = (Arc::clone(&held), lock_file.clone());
    hooked.set_open_read_hook(Some(Arc::new(move |path: &Path| {
        if path == Path::new(PAIR_JPEG) {
            let other = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .open(&probed);
            lock(&sink).push(other.is_err());
        }
        None
    })));
    (Rig::over(true, disk, hooked, Some(lock_file)), held)
}

/// Every read of the JPEG, the one a new sidecar takes its values from included, was made under the lock.
#[cfg(windows)]
fn assert_all_held(held: &Mutex<Vec<bool>>) {
    let held = lock(held);
    assert!(!held.is_empty() && held.iter().all(|held| *held), "{held:?}");
}

#[cfg(windows)]
#[test]
fn a_change_of_both_places_takes_the_lock_once_before_it_reads_the_jpeg() {
    let root = TempRoot::new("meta-lock-both");
    let (mut rig, held) = probed_rig(&root);
    rig.disk.reset_counts();

    assert!(rig.rate(RAW, 4, Some(PAIR_JPEG)).is_empty());

    assert_all_held(&held);
    // Each take of the lock makes sure of its folder, and nothing else here creates one.
    assert_eq!(rig.disk.count(FsOp::CreateDirectory), 1);
    assert_eq!((rig.sidecar_stars(), rig.jpeg_stars(PAIR_JPEG)), (Some(4), Some(4)));
}

#[cfg(windows)]
#[test]
fn a_sidecar_only_write_reads_the_jpeg_under_the_lock() {
    let root = TempRoot::new("meta-lock-only");
    let (rig, held) = probed_rig(&root);
    rig.disk.add_file(PAIR_JPEG, &rated_jpeg());

    rig.writer
        .write_sidecar_only(RAW, &adding("new"), Some(PAIR_JPEG))
        .expect("written");

    assert_all_held(&held);
}

#[cfg(windows)]
#[test]
fn a_write_of_settings_reads_the_jpeg_under_the_lock() {
    let root = TempRoot::new("meta-lock-settings");
    let (rig, held) = probed_rig(&root);
    rig.disk.add_file(PAIR_JPEG, &rated_jpeg());
    let block = SettingsBlock::of(&ToneSettings {
        exposure: 10,
        ..ToneSettings::default()
    })
    .expect("something to write");
    let request = SettingsRequest {
        photo: RAW,
        block: Some(&block),
        expected: SettingsExpected::Anything,
        jpeg: Some(PAIR_JPEG),
    };

    // The switch for settings is off in this rig's file.
    rig.disk
        .add_file(SETTINGS, br#"{"ratingEnabled":true,"jpegXmp":true,"settingsXmp":true}"#);
    rig.writer.write_settings(&request).expect("written");

    assert_all_held(&held);
}

#[test]
fn a_lock_that_cannot_be_had_fails_both_places_and_writes_neither() {
    let root = TempRoot::new("meta-lock-failed");
    let folder = root.join("metadata-write.lock");
    std::fs::create_dir(&folder).expect("a folder in its place");
    let disk = Arc::new(FakeFileSystem::new());
    let mut rig = Rig::over(true, disk.clone(), disk, Some(folder));

    let failed = rig.rate(RAW, 4, Some(PAIR_JPEG));

    assert!(
        matches!(&failed[0].failure, MetadataFailure::Sidecar(SidecarError::Io(_))),
        "{failed:?}"
    );
    assert_eq!(rig.disk.file_content(PAIR_SIDECAR), None);
    assert_eq!(rig.bytes(PAIR_JPEG), jpeg());
}

// ---- view model ---------------------------------------------------------------------------------------------------------------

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

/// One lone JPEG on screen, rating on and the JPEG switch as the settings file says.
fn window(jpeg_on: bool) -> (MainEnv, String) {
    let (env, shown, _) = window_of(jpeg_on, &["1.jpg"]);
    (env, shown)
}

/// [`window`] with these JPEGs in the folder, the first one on screen; also the paths of all.
fn window_of(jpeg_on: bool, names: &[&str]) -> (MainEnv, String, Vec<String>) {
    let mut env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| settings.raw_support_enabled = false),
        ..EnvOptions::default()
    });
    let settings_file = env.paths.metadata_settings_file();
    std::fs::create_dir_all(settings_file.parent().expect("data folder")).expect("data folder");
    std::fs::write(
        &settings_file,
        format!(r#"{{"ratingEnabled":true,"jpegXmp":{jpeg_on}}}"#),
    )
    .expect("settings");
    let file_system: Arc<dyn FileSystem> = Arc::new(pr_core::io::physical::PhysicalFileSystem);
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
    let (folder, paths) = env.images("album", names);
    for path in &paths {
        std::fs::write(path, jpeg()).expect("photo");
    }
    env.open(&folder);
    let shown = env.vm.catalog().current().expect("photo").path().to_owned();
    (env, shown, paths)
}

fn stars_in(path: &str) -> Option<u8> {
    read_jpeg_xmp(&pr_core::io::physical::PhysicalFileSystem, path, &LabelNames::default())
        .expect("jpeg")
        .rating
        .map(Rating::stars)
}

#[test]
fn a_rating_written_into_the_photo_keeps_its_preview_and_updates_the_catalog() {
    let (mut env, photo) = window(true);
    assert_eq!(env.vm.jpeg_switch_state(), Some(true));
    assert!(env.preview_service.try_get_cached_preview_path(&photo).is_some());

    env.vm.apply_metadata(stars(4), false);
    env.settle();

    assert_eq!(stars_in(&photo), Some(4));
    let length = std::fs::metadata(&photo).expect("photo").len();
    let known = env.vm.catalog().find(&photo).expect("entry").length;
    assert_eq!(known, i64::try_from(length).ok());
    assert!(env.preview_service.try_get_cached_preview_path(&photo).is_some());
    assert_eq!(env.vm.metadata_value(&photo).rating.map(Rating::stars), Some(4));

    env.vm.undo();
    env.settle();
    assert_eq!(stars_in(&photo), Some(0));
    // Read again from the disk after the undo.
    assert_eq!(env.vm.metadata_value(&photo).rating.map(Rating::stars), Some(0));
}

#[test]
fn a_rating_of_the_other_compare_cell_keeps_that_cell_selected() {
    let (mut env, current, _) = window_of(true, &["photo.jpg", "photo (1).jpg"]);
    // A photo with a numbered copy opens in Compare.
    assert!(env.vm.compare().is_visible());
    let left = env.vm.compare().left_path().expect("left").to_owned();
    let right = env.vm.compare().right_path().expect("right").to_owned();
    // The cell that is not the current photo of the catalog.
    let (other, unrated) = if left == current {
        env.vm.select_compare_right();
        (right, left)
    } else {
        env.vm.select_compare_left();
        (left, right)
    };

    env.vm.apply_metadata(stars(4), false);
    env.settle();

    assert_eq!(stars_in(&other), Some(4));
    assert_eq!(stars_in(&unrated), None);
    assert_eq!(env.vm.compare().selected_path(), Some(other.as_str()));
}

#[test]
fn the_jpeg_switch_is_kept_and_works_only_with_rating_on() {
    let (mut env, photo) = window(false);
    assert_eq!(env.vm.jpeg_switch_state(), Some(false));
    env.vm.apply_metadata(stars(4), false);
    env.settle();
    assert_eq!(std::fs::read(&photo).expect("photo"), jpeg());

    env.vm.toggle_jpeg_xmp();
    env.settle();
    let saved = std::fs::read_to_string(env.paths.metadata_settings_file()).expect("settings");
    assert!(
        saved.contains("\"jpegXmp\": true") || saved.contains("\"jpegXmp\":true"),
        "{saved}"
    );
    env.vm.apply_metadata(stars(2), false);
    env.settle();
    assert_eq!(stars_in(&photo), Some(2));

    env.vm.toggle_rating();
    env.settle();
    env.vm.toggle_jpeg_xmp();
    assert_eq!(env.vm.jpeg_switch_state(), Some(true));
}
