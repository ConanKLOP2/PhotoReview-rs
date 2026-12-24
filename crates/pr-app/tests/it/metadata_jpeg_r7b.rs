//! R7b: the JPEG switch of the rating writer, its coordinator and the view model. Rust-only, no C# counterpart. The
//! JPEGs are synthetic: the segment structure is real, the image data is one byte.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::metadata::{
    MetadataCoordinator, MetadataEvent, MetadataFailure, MetadataWriter, NotSaved, Place, RatingStore,
    SettingsMetadataWriter,
};
use pr_app::localization::feature_texts::{FeatureText, text_for};
use pr_app::overlay::tools_menu;
use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::metadata::{
    LabelNames, Rating, SidecarError, TargetRefusal, XmpChange, patch_jpeg, read_jpeg_xmp, read_photo_xmp,
};
use pr_test_support::FakeFileSystem;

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
        disk.add_file(RAW, b"raw");
        disk.add_file(PAIR_JPEG, &jpeg());
        disk.add_file(LONE, &jpeg());
        let settings = format!(r#"{{"ratingEnabled":true,"jpegXmp":{jpeg_on}}}"#);
        disk.add_file(SETTINGS, settings.as_bytes());
        let replacer = Arc::new(Replacer {
            disk: disk.clone(),
            read_only: Mutex::new(HashSet::new()),
        });
        let writer = Arc::new(SettingsMetadataWriter::new(
            disk.clone(),
            replacer.clone(),
            Arc::new(SystemClock),
            SETTINGS.into(),
            r"C:\data\xmp-backup".into(),
        ));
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
