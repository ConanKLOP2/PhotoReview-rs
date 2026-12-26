//! Mutation killers for R5b (`docs/LIGHTROOM-PLAN.md`): the sidecar read of the metadata coordinator and the production
//! `SettingsMetadataWriter` (switch, label names, own choice) over an in-memory disk. Rust-only, no C# counterpart.

use crate::support;

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::metadata::{
    MetadataCoordinator, MetadataEvent, MetadataFailure, MetadataWriter, RatingStore, SettingsMetadataWriter,
};
use pr_app::coordinators::zoom_detail::{BackgroundJob, BackgroundRunner};
use pr_core::abstractions::{FileReplacer, FileSystem};
use pr_core::metadata::{Flag, Label, Rating, Replaced, TextField, XmpChange, XmpMetadata};
use pr_core::settings::metadata_settings::MetadataTemplate;
use pr_test_support::{FakeClock, FakeFileSystem, FsOp, HookFileSystem};
use support::main_env::{EnvOptions, MainEnv};

const PHOTO: &str = r"C:\photos\a.cr3";
const SIDECAR: &str = r"C:\photos\a.xmp";
const SETTINGS: &str = r"C:\data\metadata-settings.json";
const BACKUPS: &str = r"C:\data\xmp-backup";

fn guard<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().expect("test mutex")
}

// ---- fixture ----------------------------------------------------------------------------------------------------------------

/// `ReplaceFileW` on the in-memory disk.
struct DiskReplacer(Arc<FakeFileSystem>);

impl FileReplacer for DiskReplacer {
    fn is_read_only(&self, _path: &Path) -> io::Result<bool> {
        Ok(false)
    }

    fn replace(&self, target: &Path, replacement: &Path, displaced: &Path) -> io::Result<()> {
        self.0.move_file(target, displaced)?;
        self.0.move_file(replacement, target)
    }
}

fn writer_over(disk: &Arc<FakeFileSystem>) -> SettingsMetadataWriter {
    SettingsMetadataWriter::new(
        disk.clone(),
        Arc::new(DiskReplacer(disk.clone())),
        Arc::new(FakeClock::new()),
        PathBuf::from(SETTINGS),
        PathBuf::from(BACKUPS),
    )
}

struct Rig {
    disk: Arc<FakeFileSystem>,
    writer: Arc<SettingsMetadataWriter>,
}

impl Rig {
    fn new() -> Self {
        let disk = Arc::new(FakeFileSystem::new());
        disk.add_file(PHOTO, b"raw");
        disk.add_dir(r"C:\photos");
        disk.add_dir(r"C:\data");
        let writer = Arc::new(writer_over(&disk));
        Self { disk, writer }
    }

    fn with_settings(text: &str) -> Self {
        let rig = Self::new();
        rig.disk.add_file(SETTINGS, text.as_bytes());
        rig
    }

    fn sidecar_text(&self) -> Option<String> {
        self.disk
            .file_content(SIDECAR)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }
}

fn stars(count: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(count).expect("valid stars"))
}

fn xmp(attributes: &str) -> Vec<u8> {
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
         <rdf:Description rdf:about=\"\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" {attributes}/>\
         </rdf:RDF></x:xmpmeta>"
    )
    .into_bytes()
}

fn is_switched_off(result: Result<Replaced, MetadataFailure>) -> bool {
    matches!(result, Err(MetadataFailure::SwitchedOff))
}

// ---- the sidecar read -------------------------------------------------------------------------------------------------------

#[test]
fn the_read_returns_what_the_sidecar_holds_with_the_label_names_of_the_settings_file() {
    let rig = Rig::with_settings(r#"{"version":1,"labelNames":{"green":"Approved"}}"#);
    rig.disk
        .add_file(SIDECAR, &xmp("xmp:Rating=\"3\" xmp:Label=\"Approved\""));

    let read = rig.writer.read(PHOTO).expect("a readable sidecar");

    assert_eq!(read.rating.map(Rating::stars), Some(3));
    assert_eq!(read.label, Some(Label::Green), "the names come from the settings file");
    assert_eq!(read.flag, None);
}

#[test]
fn the_read_keeps_an_unknown_label_text_without_a_settings_file() {
    let rig = Rig::new();
    rig.disk
        .add_file(SIDECAR, &xmp("xmp:Rating=\"5\" xmp:Label=\"Approved\""));

    let read = rig.writer.read(PHOTO).expect("a readable sidecar");

    assert_eq!(read.rating.map(Rating::stars), Some(5));
    assert_eq!(read.label, Some(Label::Custom("Approved".to_owned())));
}

#[test]
fn the_read_works_with_a_settings_file_that_cannot_be_understood() {
    let rig = Rig::with_settings("{ damaged");
    rig.disk.add_file(SIDECAR, &xmp("xmp:Rating=\"2\""));

    let read = rig.writer.read(PHOTO).expect("a readable sidecar");

    assert_eq!(read.rating.map(Rating::stars), Some(2));
}

#[test]
fn a_photo_without_a_sidecar_reads_as_empty() {
    let rig = Rig::new();
    assert_eq!(rig.writer.read(PHOTO), Some(XmpMetadata::default()));
}

#[test]
fn a_sidecar_that_vanishes_before_it_is_opened_reads_as_empty() {
    let rig = Rig::new();
    rig.disk.add_file(SIDECAR, &xmp("xmp:Rating=\"4\""));
    rig.disk.fail(FsOp::OpenRead, SIDECAR, io::ErrorKind::NotFound);

    assert_eq!(rig.writer.read(PHOTO), Some(XmpMetadata::default()));
}

#[test]
fn a_sidecar_that_cannot_be_opened_is_unknown_and_not_empty() {
    let rig = Rig::new();
    rig.disk.add_file(SIDECAR, &xmp("xmp:Rating=\"4\""));
    rig.disk.fail(FsOp::OpenRead, SIDECAR, io::ErrorKind::PermissionDenied);

    assert_eq!(rig.writer.read(PHOTO), None, "the values already known must stay");
}

#[test]
fn a_document_the_parser_refuses_and_a_photo_without_a_sidecar_target_read_as_empty() {
    let rig = Rig::new();
    rig.disk.add_file(SIDECAR, b"<not xmp");
    assert_eq!(rig.writer.read(PHOTO), Some(XmpMetadata::default()));

    rig.disk.add_file(r"C:\photos\b.dng", b"raw");
    rig.disk.add_file(r"C:\photos\b.xmp", &xmp("xmp:Rating=\"4\""));
    assert_eq!(
        rig.writer.read(r"C:\photos\b.dng"),
        Some(XmpMetadata::default()),
        "a DNG gets no sidecar"
    );
}

#[test]
fn the_debug_text_names_the_type_and_hides_the_paths() {
    let rig = Rig::new();
    assert_eq!(format!("{:?}", rig.writer), "SettingsMetadataWriter { .. }");
}

// ---- the switch and the own choice ------------------------------------------------------------------------------------------

#[test]
fn a_write_is_refused_while_the_file_says_off_and_this_window_did_not_switch() {
    let rig = Rig::new();
    assert!(is_switched_off(rig.writer.write(PHOTO, &stars(3), None)));
    assert_eq!(rig.sidecar_text(), None);

    rig.disk.add_file(SETTINGS, br#"{"version":1,"ratingEnabled":true}"#);
    assert!(rig.writer.write(PHOTO, &stars(3), None).is_ok());
    assert_eq!(
        rig.writer.read(PHOTO).and_then(|read| read.rating).map(Rating::stars),
        Some(3)
    );
}

#[test]
fn a_switch_on_made_here_writes_before_the_file_says_on() {
    let rig = Rig::new();
    rig.writer.announce(true);

    assert!(rig.writer.write(PHOTO, &stars(2), None).is_ok());

    assert_eq!(
        rig.writer.read(PHOTO).and_then(|read| read.rating).map(Rating::stars),
        Some(2)
    );
    assert!(!rig.writer.load_enabled(), "the file itself was not touched");
}

#[test]
fn a_saved_switch_on_hands_the_decision_back_to_the_file() {
    let rig = Rig::new();
    rig.writer.announce(true);
    rig.writer.save_enabled(true).expect("saved");
    assert!(rig.writer.load_enabled());
    assert!(rig.writer.write(PHOTO, &stars(1), None).is_ok());

    // Another window (or a later save) says off: nothing of this window's choice is left.
    rig.writer.save_enabled(false).expect("saved");

    assert!(is_switched_off(rig.writer.write(PHOTO, &stars(5), None)));
    assert_eq!(
        rig.writer.read(PHOTO).and_then(|read| read.rating).map(Rating::stars),
        Some(1)
    );
}

#[test]
fn a_saved_switch_off_does_not_end_a_switch_on_that_is_still_on_its_way() {
    let rig = Rig::new();
    rig.writer.announce(true);

    // The save of an older switch off comes back first.
    rig.writer.save_enabled(false).expect("saved");

    assert!(
        rig.writer.write(PHOTO, &stars(4), None).is_ok(),
        "the newer switch on still counts"
    );
}

#[test]
fn what_was_accepted_before_a_switch_off_is_still_written() {
    let rig = Rig::with_settings(r#"{"version":1,"ratingEnabled":true}"#);
    rig.writer.announce(false);
    rig.writer.save_enabled(false).expect("saved");

    assert!(!rig.writer.load_enabled());
    assert!(rig.writer.write(PHOTO, &stars(3), None).is_ok());
}

#[test]
fn a_switch_on_that_lands_after_a_switch_off_keeps_the_switch_off_choice() {
    let rig = Rig::with_settings(r#"{"version":1,"ratingEnabled":true}"#);
    rig.writer.announce(false);
    rig.writer.save_enabled(true).expect("saved");
    // The file is switched off from outside meanwhile.
    rig.disk.add_file(SETTINGS, br#"{"version":1,"ratingEnabled":false}"#);

    assert!(
        rig.writer.write(PHOTO, &stars(3), None).is_ok(),
        "the switch off here stays"
    );
}

#[test]
fn a_settings_file_that_cannot_be_understood_writes_nothing_even_after_an_own_switch() {
    let rig = Rig::with_settings("{ damaged");
    rig.writer.announce(true);

    let result = rig.writer.write(PHOTO, &stars(3), None);

    assert!(matches!(result, Err(MetadataFailure::SettingsNotUnderstood)));
    assert_eq!(rig.sidecar_text(), None);
    assert!(rig.writer.save_enabled(true).is_err(), "the file is left as it is");
    assert_eq!(rig.disk.file_content(SETTINGS), Some(b"{ damaged".to_vec()));
}

#[test]
fn two_writes_list_the_backup_folder_once() {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(PHOTO, b"raw");
    disk.add_file(SIDECAR, &xmp("xmp:Rating=\"1\""));
    disk.add_file(SETTINGS, br#"{"version":1,"ratingEnabled":true}"#);
    let listings = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&listings);
    let hooks = Arc::new(HookFileSystem::new(disk.clone()));
    hooks.set_enumerate_files_hook(Some(Arc::new(move |directory: &Path| {
        if directory == Path::new(BACKUPS) {
            count.fetch_add(1, Ordering::SeqCst);
        }
        None
    })));
    let writer = SettingsMetadataWriter::new(
        hooks,
        Arc::new(DiskReplacer(disk.clone())),
        Arc::new(FakeClock::new()),
        PathBuf::from(SETTINGS),
        PathBuf::from(BACKUPS),
    );

    assert!(writer.write(PHOTO, &stars(3), None).is_ok());
    assert!(writer.write(PHOTO, &stars(5), None).is_ok());

    let backups = disk
        .all_files()
        .into_iter()
        .filter(|path| path.starts_with(BACKUPS) && path.extension().is_some_and(|e| e == "xmp"))
        .count();
    assert_eq!((backups, listings.load(Ordering::SeqCst)), (2, 1));
}

// ---- the metadata template --------------------------------------------------------------------------------------------------

#[test]
fn a_template_change_is_stored_on_a_first_run_and_read_by_the_next_start() {
    let disk = Arc::new(FakeFileSystem::new());

    writer_over(&disk)
        .save_template(&[(TextField::Creator, vec!["Ann".to_owned()])])
        .expect("saved into a data folder that did not exist");

    assert_eq!(
        writer_over(&disk).load_template(),
        MetadataTemplate {
            creator: vec!["Ann".to_owned()],
            ..MetadataTemplate::default()
        }
    );
}

#[test]
fn a_template_change_leaves_the_other_fields_and_switches_of_the_file() {
    let rig = Rig::with_settings(
        r#"{"version":1,"ratingEnabled":true,"jpegXmp":true,"metadataTemplate":{"creator":["Ann"],"usageTerms":"Ask"}}"#,
    );

    rig.writer
        .save_template(&[
            (TextField::Copyright, vec!["(c)".to_owned()]),
            (TextField::UsageTerms, Vec::new()),
        ])
        .expect("saved");

    let next = writer_over(&rig.disk);
    assert_eq!(
        next.load_template(),
        MetadataTemplate {
            creator: vec!["Ann".to_owned()],
            copyright: "(c)".to_owned(),
            usage_terms: String::new(),
        }
    );
    assert!(next.load_enabled() && next.load_jpeg_xmp());
}

// ---- the coordinator -------------------------------------------------------------------------------------------------------

struct InlineRunner;

impl BackgroundRunner for InlineRunner {
    fn run(&self, _name: &'static str, job: BackgroundJob) {
        job();
    }
}

#[derive(Default)]
struct Scripted {
    fail: bool,
    reads: Mutex<Vec<String>>,
    answer: Mutex<Option<XmpMetadata>>,
}

impl MetadataWriter for Scripted {
    fn write(
        &self,
        _photo: &str,
        _change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        if self.fail {
            Err(MetadataFailure::Folder(io::Error::other("scripted")))
        } else {
            Ok(Replaced::Nothing)
        }
    }

    fn read(&self, photo: &str) -> Option<XmpMetadata> {
        guard(&self.reads).push(photo.to_owned());
        guard(&self.answer).clone()
    }
}

type Events = Arc<Mutex<Vec<MetadataEvent>>>;

fn coordinator(writer: &Arc<Scripted>) -> (MetadataCoordinator, Events) {
    let events: Events = Arc::default();
    let sink = Arc::clone(&events);
    let coordinator = MetadataCoordinator::new(writer.clone(), Arc::new(InlineRunner), move |event| {
        guard(&sink).push(event);
    });
    (coordinator, events)
}

fn take(events: &Events) -> Vec<MetadataEvent> {
    std::mem::take(&mut *guard(events))
}

#[test]
fn only_a_written_label_names_its_photo_and_change() {
    let green = XmpChange::Label(Some(Label::Green));
    let (mut ok, events) = coordinator(&Arc::new(Scripted::default()));
    ok.submit(PHOTO, green.clone());
    ok.submit(PHOTO, stars(2));
    ok.submit(PHOTO, XmpChange::Flag(Flag::Picked));
    let labels: Vec<_> = take(&events).iter().map(MetadataEvent::written_label).collect();
    assert_eq!(labels, vec![Some((PHOTO.to_owned(), green.clone())), None, None]);

    let (mut failing, events) = coordinator(&Arc::new(Scripted {
        fail: true,
        ..Scripted::default()
    }));
    failing.submit(PHOTO, green);
    let labels: Vec<_> = take(&events).iter().map(MetadataEvent::written_label).collect();
    assert_eq!(labels, vec![None], "a failed write wrote no label");
}

#[test]
fn a_read_is_pending_until_its_answer_is_applied_and_the_answer_becomes_the_saved_value() {
    let wanted = XmpMetadata {
        rating: Rating::new(4),
        flag: Some(Flag::Picked),
        label: Some(Label::Blue),
        ..Default::default()
    };
    let writer = Arc::new(Scripted {
        answer: Mutex::new(Some(wanted.clone())),
        ..Scripted::default()
    });
    let (mut coordinator, events) = coordinator(&writer);
    assert!(!coordinator.is_reading());

    coordinator.request_read(PHOTO);

    assert!(coordinator.is_reading(), "the answer is not applied yet");
    assert_eq!(coordinator.value(PHOTO), XmpMetadata::default());
    let mut reported = take(&events);
    assert_eq!(reported.len(), 1);
    assert!(coordinator.complete(reported.remove(0)).is_none());
    assert!(!coordinator.is_reading());
    assert_eq!(coordinator.value(PHOTO), wanted);
}

#[test]
fn a_read_that_could_not_be_done_leaves_the_known_values() {
    let writer = Arc::new(Scripted::default());
    *guard(&writer.answer) = Some(XmpMetadata {
        rating: Rating::new(2),
        ..XmpMetadata::default()
    });
    let (mut coordinator, events) = coordinator(&writer);
    coordinator.request_read(PHOTO);
    for event in take(&events) {
        coordinator.complete(event);
    }
    assert_eq!(coordinator.value(PHOTO).rating, Rating::new(2));

    *guard(&writer.answer) = None;
    coordinator.request_read(PHOTO);
    for event in take(&events) {
        coordinator.complete(event);
    }

    assert!(!coordinator.is_reading());
    assert_eq!(coordinator.value(PHOTO).rating, Rating::new(2), "unknown is not empty");
}

#[test]
fn a_hold_stops_a_read_of_its_photo_and_only_the_newest_request_waits() {
    let writer = Arc::new(Scripted::default());
    let (mut coordinator, events) = coordinator(&writer);
    coordinator.hold_all();

    coordinator.request_read(r"C:\photos\a.cr3");
    coordinator.request_read(r"C:\photos\b.cr3");

    assert!(guard(&writer.reads).is_empty(), "held");
    assert!(take(&events).is_empty());
    assert!(coordinator.is_reading());

    coordinator.release();

    assert_eq!(*guard(&writer.reads), vec![r"C:\photos\b.cr3".to_owned()]);
    assert_eq!(take(&events).len(), 1);
}

#[test]
fn a_hold_of_one_base_name_lets_the_read_of_another_photo_run() {
    let writer = Arc::new(Scripted::default());
    let (mut coordinator, events) = coordinator(&writer);
    coordinator.hold_for(r"C:\photos\a.cr3");

    coordinator.request_read(r"C:\photos\a.cr3");
    assert!(guard(&writer.reads).is_empty());

    coordinator.request_read(r"C:\photos\b.cr3");
    assert_eq!(*guard(&writer.reads), vec![r"C:\photos\b.cr3".to_owned()]);
    assert_eq!(take(&events).len(), 1);
}

// ---- the view model: switch jobs, reads and the change sets -----------------------------------------------------------------

const SWITCH: &str = "rating-switch";
const WRITE: &str = "metadata-write";

/// A writer that can fail, and answers every read with 4 stars.
#[derive(Default)]
struct Flaky {
    fail: AtomicBool,
}

impl MetadataWriter for Flaky {
    fn write(
        &self,
        _photo: &str,
        _change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        if self.fail.load(Ordering::SeqCst) {
            Err(MetadataFailure::Folder(io::Error::other("scripted failure")))
        } else {
            Ok(Replaced::Nothing)
        }
    }

    fn read(&self, _photo: &str) -> Option<XmpMetadata> {
        Some(XmpMetadata {
            rating: Rating::new(4),
            ..XmpMetadata::default()
        })
    }
}

/// A switch store whose saves answer from a script (then `Ok`).
struct ScriptStore {
    on_disk: bool,
    saves: Mutex<VecDeque<io::Result<()>>>,
}

impl ScriptStore {
    fn new(on_disk: bool, saves: Vec<io::Result<()>>) -> Arc<Self> {
        Arc::new(Self {
            on_disk,
            saves: Mutex::new(saves.into()),
        })
    }
}

impl RatingStore for ScriptStore {
    fn load_enabled(&self) -> bool {
        self.on_disk
    }

    fn save_enabled(&self, _enabled: bool) -> io::Result<()> {
        guard(&self.saves).pop_front().unwrap_or(Ok(()))
    }
}

fn no_raw() -> EnvOptions {
    EnvOptions {
        settings: Box::new(|settings| settings.raw_support_enabled = false),
        ..EnvOptions::default()
    }
}

/// A window on a folder of two JPEGs, rating `on`, over the flaky writer.
fn window(on: bool) -> (MainEnv, Arc<Flaky>, String) {
    let mut env = MainEnv::with_options(no_raw());
    let writer = Arc::new(Flaky::default());
    env.vm.set_metadata_writer(writer.clone(), on);
    let (folder, _) = env.images("album", &["1.jpg", "2.jpg"]);
    env.open(&folder);
    let photo = Path::new(&folder).join("1.jpg").to_string_lossy().into_owned();
    (env, writer, photo)
}

#[test]
fn the_view_model_is_not_idle_while_the_switch_loads_or_saves() {
    let mut env = MainEnv::with_options(no_raw());
    env.vm.set_metadata_writer(Arc::new(Flaky::default()), false);
    env.settle();

    env.vm.set_rating_store(ScriptStore::new(false, Vec::new()));
    assert!(!env.vm.is_idle(), "the load has not run");
    assert!(env.runner.run_tagged(SWITCH));
    env.pump();

    env.vm.toggle_rating();
    assert!(!env.vm.is_idle(), "the save has not run");
    assert!(env.runner.run_tagged(SWITCH));
    env.pump();
    assert!(env.vm.rating_enabled());
}

#[test]
fn a_load_that_comes_back_after_an_own_switch_does_not_undo_it() {
    let mut env = MainEnv::with_options(no_raw());
    env.vm.set_metadata_writer(Arc::new(Flaky::default()), false);
    env.vm.set_rating_store(ScriptStore::new(false, Vec::new()));
    env.vm.toggle_rating();
    assert!(env.vm.rating_enabled());

    // The load (queued first) answers "off".
    assert!(env.runner.run_at(0));
    env.pump();

    assert!(
        env.vm.rating_enabled(),
        "the user's choice counts, not the older file value"
    );
}

#[test]
fn a_load_that_agrees_with_the_window_changes_nothing_and_one_that_differs_is_followed() {
    let mut env = MainEnv::with_options(no_raw());
    env.vm.set_metadata_writer(Arc::new(Flaky::default()), false);
    env.vm.set_rating_store(ScriptStore::new(true, Vec::new()));
    assert!(env.runner.run_tagged(SWITCH));
    let changes = env.pump();
    assert!(env.vm.rating_enabled());
    assert!(changes.metadata);

    let mut same = MainEnv::with_options(no_raw());
    same.vm.set_metadata_writer(Arc::new(Flaky::default()), true);
    same.vm.set_rating_store(ScriptStore::new(true, Vec::new()));
    assert!(same.runner.run_tagged(SWITCH));
    assert!(!same.pump().metadata, "the same value is no change");
}

#[test]
fn a_failed_save_of_an_older_switch_does_not_switch_off_while_a_newer_one_waits() {
    let mut env = MainEnv::with_options(no_raw());
    env.vm.set_metadata_writer(Arc::new(Flaky::default()), false);
    env.vm.set_rating_store(ScriptStore::new(
        false,
        vec![Err(io::Error::other("scripted save failure"))],
    ));
    assert!(env.runner.run_tagged(SWITCH));
    env.pump();
    // On, off, on: three saves wait, the newest wanted value is "on".
    env.vm.toggle_rating();
    env.vm.toggle_rating();
    env.vm.toggle_rating();
    assert!(env.vm.rating_enabled());

    assert!(env.runner.run_at(0));
    let changes = env.pump();

    assert!(env.vm.rating_enabled(), "two saves are still on their way");
    assert!(!changes.metadata);
    assert!(env.vm.status_text().starts_with("The rating switch was not saved ("));
    env.settle();
    assert!(env.vm.rating_enabled());
}

#[test]
fn a_failed_save_of_a_switch_off_leaves_it_off_and_reports_it_without_a_second_switch() {
    let mut env = MainEnv::with_options(no_raw());
    env.vm.set_metadata_writer(Arc::new(Flaky::default()), true);
    env.vm.set_rating_store(ScriptStore::new(
        true,
        vec![Err(io::Error::other("scripted save failure"))],
    ));
    assert!(env.runner.run_tagged(SWITCH));
    env.pump();
    env.vm.toggle_rating();
    assert!(!env.vm.rating_enabled());

    assert!(env.runner.run_tagged(SWITCH));
    let changes = env.pump();

    assert!(!env.vm.rating_enabled());
    assert!(!changes.metadata, "off is already shown: nothing is switched again");
    assert!(env.vm.status_text().starts_with("The rating switch was not saved ("));
}

#[test]
fn the_view_model_is_not_idle_while_the_sidecar_read_waits() {
    let mut env = MainEnv::with_options(no_raw());
    env.vm.set_metadata_writer(Arc::new(Flaky::default()), true);
    let (folder, _) = env.images("album", &["1.jpg"]);
    env.vm.open_folder(&folder, None).expect("open");

    env.settle_holding("everything but the sidecar read", &[WRITE], |_| false);
    assert!(env.runner.count_of(WRITE) > 0, "the read is queued");
    assert!(!env.vm.is_idle());

    env.settle();
    let photo = Path::new(&folder).join("1.jpg").to_string_lossy().into_owned();
    assert_eq!(env.vm.metadata_value(&photo).rating, Rating::new(4));
}

#[test]
fn a_key_reports_a_changed_metadata_view() {
    let (mut env, _, _) = window(true);

    let changes = env
        .vm
        .apply_metadata(XmpChange::Rating(Rating::new(3).expect("stars")), false);

    assert!(changes.metadata, "the badge shows the new value at once");
}

#[test]
fn a_write_report_changes_the_view_only_when_the_shown_value_changes() {
    let (mut env, writer, photo) = window(true);
    env.vm
        .apply_metadata(XmpChange::Rating(Rating::new(3).expect("stars")), false);
    assert_eq!(env.vm.metadata_value(&photo).rating, Rating::new(3));

    assert!(env.runner.run_tagged(WRITE));
    let saved = env.pump();
    assert!(!saved.metadata, "what was shown is what is saved");

    writer.fail.store(true, Ordering::SeqCst);
    env.vm
        .apply_metadata(XmpChange::Rating(Rating::new(5).expect("stars")), false);
    assert_eq!(env.vm.metadata_value(&photo).rating, Rating::new(5));
    assert!(env.runner.run_tagged(WRITE));
    let failed = env.pump();

    assert!(failed.metadata, "the shown value falls back to the saved one");
    assert_eq!(env.vm.metadata_value(&photo).rating, Rating::new(3));
}

#[test]
fn a_write_that_fails_for_another_reason_than_the_switch_keeps_rating_on() {
    let (mut env, writer, _) = window(true);
    writer.fail.store(true, Ordering::SeqCst);
    env.vm
        .apply_metadata(XmpChange::Rating(Rating::new(2).expect("stars")), false);

    env.settle();

    assert!(env.vm.status_text().starts_with("Rating of 1.jpg was not saved: "));
    assert!(
        env.vm.rating_enabled(),
        "only a switch off in another window follows the file"
    );
}
