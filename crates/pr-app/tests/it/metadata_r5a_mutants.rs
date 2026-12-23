//! Rust-only: mutation killers for `pr_app::coordinators::metadata` (plan PR R5a). The coordinator runs over a queued
//! runner and a scripted writer: no thread, no file and no wall-clock time.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::metadata::{
    MetadataCoordinator, MetadataEvent, MetadataFailure, MetadataWriter, NotSaved, SidecarMetadataWriter,
};
use pr_app::coordinators::zoom_detail::{BackgroundJob, BackgroundRunner};
use pr_app::localization::feature_texts::{FeatureText, ValueText, text_for};
use pr_core::abstractions::{FileSystem, UiAction};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::metadata::{
    BackupStore, Flag, Label, LabelNames, Rating, Replaced, SidecarError, SidecarWriter, TargetRefusal, XmpChange,
    XmpError,
};

// ---- fixture ----------------------------------------------------------------------------------------------------------------

/// Keeps the submitted jobs; the test runs them.
#[derive(Default)]
struct QueuedRunner {
    jobs: Mutex<Vec<(&'static str, BackgroundJob)>>,
}

impl QueuedRunner {
    fn pending(&self) -> usize {
        self.jobs.lock().expect("jobs").len()
    }

    fn names(&self) -> Vec<&'static str> {
        self.jobs.lock().expect("jobs").iter().map(|(name, _)| *name).collect()
    }

    /// Runs every job that was submitted so far (and those they submit).
    fn run_all(&self) {
        loop {
            let next = {
                let mut jobs = self.jobs.lock().expect("jobs");
                if jobs.is_empty() {
                    return;
                }
                jobs.remove(0)
            };
            (next.1)();
        }
    }
}

impl BackgroundRunner for QueuedRunner {
    fn run(&self, name: &'static str, job: BackgroundJob) {
        self.jobs.lock().expect("jobs").push((name, job));
    }
}

/// Records every write; a photo whose name contains `panic` panics, one containing `fail` fails.
#[derive(Default)]
struct ScriptedWriter {
    calls: Mutex<Vec<(String, XmpChange)>>,
}

impl ScriptedWriter {
    fn calls(&self) -> Vec<(String, XmpChange)> {
        self.calls.lock().expect("calls").clone()
    }

    fn photos(&self) -> Vec<String> {
        self.calls().into_iter().map(|(photo, _)| photo).collect()
    }
}

impl MetadataWriter for ScriptedWriter {
    fn write(
        &self,
        photo: &str,
        change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        self.calls
            .lock()
            .expect("calls")
            .push((photo.to_owned(), change.clone()));
        assert!(!photo.contains("panic"), "scripted panic");
        if photo.contains("fail") {
            return Err(MetadataFailure::Folder(io::Error::other("scripted failure")));
        }
        Ok(Replaced::Nothing)
    }
}

struct Rig {
    coordinator: MetadataCoordinator,
    runner: Arc<QueuedRunner>,
    writer: Arc<ScriptedWriter>,
    events: Arc<Mutex<Vec<MetadataEvent>>>,
}

impl Rig {
    fn new() -> Self {
        let runner = Arc::new(QueuedRunner::default());
        let writer = Arc::new(ScriptedWriter::default());
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let coordinator = MetadataCoordinator::new(writer.clone(), runner.clone(), move |event| {
            sink.lock().expect("events").push(event);
        });
        Self {
            coordinator,
            runner,
            writer,
            events,
        }
    }

    /// Runs the worker and takes what it reported.
    fn work(&self) -> Vec<MetadataEvent> {
        self.runner.run_all();
        std::mem::take(&mut *self.events.lock().expect("events"))
    }

    /// Runs the worker and applies every report; the failures that must be told.
    fn settle(&mut self) -> Vec<NotSaved> {
        let events = self.work();
        events
            .into_iter()
            .filter_map(|event| self.coordinator.complete(event))
            .collect()
    }

    fn stars(&self, photo: &str) -> Option<u8> {
        self.coordinator.value(photo).rating.map(Rating::stars)
    }
}

fn stars(value: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(value).expect("stars"))
}

fn flag_waiter() -> (Arc<AtomicBool>, UiAction) {
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);
    (ran, Box::new(move || flag.store(true, Ordering::SeqCst)))
}

const ONE_RAW: &str = "C:/album/1.cr3";
const ONE_JPG: &str = "C:/album/1.jpg";
const TWO_RAW: &str = "C:/album/2.cr3";

// ---- the queue --------------------------------------------------------------------------------------------------------------

#[test]
fn a_submit_starts_one_named_job_and_a_second_submit_joins_it() {
    let mut rig = Rig::new();
    rig.coordinator.submit(ONE_RAW, stars(1));
    assert_eq!(rig.runner.names(), ["metadata-write"]);
    rig.coordinator.submit(TWO_RAW, stars(2));
    assert_eq!(rig.runner.pending(), 1, "the running drain takes the second one too");
    let failures = rig.settle();
    assert!(failures.is_empty());
    assert_eq!(rig.writer.photos(), [ONE_RAW, TWO_RAW]);
    assert!(!rig.coordinator.is_busy());
}

#[test]
fn a_new_job_starts_once_the_drain_has_ended() {
    let mut rig = Rig::new();
    rig.coordinator.submit(ONE_RAW, stars(1));
    rig.settle();
    rig.coordinator.submit(TWO_RAW, stars(2));
    assert_eq!(rig.runner.pending(), 1);
    rig.settle();
    assert_eq!(rig.writer.photos(), [ONE_RAW, TWO_RAW]);
}

#[test]
fn nothing_submitted_while_held_starts_no_job() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.submit(ONE_RAW, stars(1));
    assert_eq!(rig.runner.pending(), 0);
    assert!(rig.writer.calls().is_empty());
    assert!(rig.coordinator.is_busy());
}

#[test]
fn a_newer_value_of_the_same_photo_and_field_replaces_the_waiting_one() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.submit(ONE_RAW, stars(1));
    rig.coordinator.submit("C:/ALBUM/1.CR3", stars(4));
    assert_eq!(rig.stars(ONE_RAW), Some(4));
    rig.coordinator.release();
    let failures = rig.settle();
    assert!(failures.is_empty());
    assert_eq!(rig.writer.calls(), [("C:/ALBUM/1.CR3".to_owned(), stars(4))]);
    assert!(!rig.coordinator.is_busy());
}

#[test]
fn other_fields_and_other_photos_keep_their_own_waiting_value() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.submit(ONE_RAW, stars(1));
    rig.coordinator.submit(ONE_RAW, XmpChange::Flag(Flag::Picked));
    rig.coordinator.submit(ONE_RAW, XmpChange::Label(Some(Label::Red)));
    rig.coordinator.submit(TWO_RAW, stars(2));
    rig.coordinator.release();
    rig.settle();
    assert_eq!(
        rig.writer.calls(),
        [
            (ONE_RAW.to_owned(), stars(1)),
            (ONE_RAW.to_owned(), XmpChange::Flag(Flag::Picked)),
            (ONE_RAW.to_owned(), XmpChange::Label(Some(Label::Red))),
            (TWO_RAW.to_owned(), stars(2)),
        ]
    );
}

#[test]
fn a_replaced_value_moves_to_the_back_of_the_queue() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.submit(ONE_RAW, stars(1));
    rig.coordinator.submit(TWO_RAW, stars(2));
    rig.coordinator.submit(ONE_RAW, stars(3));
    rig.coordinator.release();
    rig.settle();
    assert_eq!(
        rig.writer.calls(),
        [(TWO_RAW.to_owned(), stars(2)), (ONE_RAW.to_owned(), stars(3))]
    );
}

#[test]
fn a_value_replaced_while_it_runs_is_written_again_and_both_reports_are_kept_in_order() {
    let mut rig = Rig::new();
    rig.coordinator.submit(ONE_RAW, stars(1));
    let first = rig.work();
    assert_eq!(first.len(), 1);
    rig.coordinator.submit(ONE_RAW, stars(2));
    assert!(rig.coordinator.has_newer_write(ONE_RAW, &stars(1)));
    let told = first
        .into_iter()
        .filter_map(|event| rig.coordinator.complete(event))
        .count();
    assert_eq!(told, 0);
    assert!(rig.coordinator.is_busy(), "the newer key is still on its way");
    assert_eq!(rig.stars(ONE_RAW), Some(2));
    rig.settle();
    assert_eq!(rig.writer.calls().len(), 2);
    assert!(!rig.coordinator.is_busy());
}

// ---- the worker -------------------------------------------------------------------------------------------------------------

#[test]
fn a_panicking_write_is_reported_and_the_worker_goes_on() {
    let mut rig = Rig::new();
    rig.coordinator.submit("C:/album/panic.cr3", stars(1));
    rig.coordinator.submit(TWO_RAW, stars(2));
    let failures = rig.settle();
    assert_eq!(rig.writer.calls().len(), 2);
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].photo, "C:/album/panic.cr3");
    assert!(matches!(&failures[0].failure, MetadataFailure::Panicked(text) if text.contains("scripted panic")));
    assert_eq!(rig.stars(TWO_RAW), Some(2));
    assert_eq!(rig.stars("C:/album/panic.cr3"), None);
}

#[test]
fn a_hold_stops_the_worker_between_two_writes() {
    let mut rig = Rig::new();
    rig.coordinator.submit(ONE_RAW, stars(1));
    rig.coordinator.submit(TWO_RAW, stars(2));
    rig.coordinator.hold_for(TWO_RAW);
    let failures = rig.settle();
    assert!(failures.is_empty());
    assert_eq!(rig.writer.photos(), [ONE_RAW], "the held one stays");
    assert!(rig.coordinator.is_busy());
    assert_eq!(rig.runner.pending(), 0, "the drain ended, nothing runs by itself");
    rig.coordinator.release();
    assert_eq!(rig.runner.pending(), 1);
    rig.settle();
    assert_eq!(rig.writer.photos(), [ONE_RAW, TWO_RAW]);
}

// ---- hold -------------------------------------------------------------------------------------------------------------------

#[test]
fn hold_for_holds_the_base_name_of_a_photo_and_runs_the_others() {
    let mut rig = Rig::new();
    rig.coordinator.hold_for(ONE_JPG);
    rig.coordinator.submit(ONE_RAW, stars(1));
    rig.coordinator.submit("C:/album/1x.cr3", stars(3));
    rig.coordinator.submit(TWO_RAW, stars(2));
    rig.settle();
    assert_eq!(rig.writer.photos(), ["C:/album/1x.cr3", TWO_RAW]);
    assert!(rig.coordinator.has_writes_for(ONE_RAW));
    rig.coordinator.release();
    rig.settle();
    assert_eq!(rig.writer.photos(), ["C:/album/1x.cr3", TWO_RAW, ONE_RAW]);
}

#[test]
fn hold_for_ignores_letter_case_and_folder() {
    let mut rig = Rig::new();
    rig.coordinator.hold_for("C:/ALBUM/1.JPG");
    rig.coordinator.submit(ONE_RAW, stars(1));
    rig.coordinator.submit("C:/other/1.cr3", stars(2));
    rig.settle();
    assert_eq!(rig.writer.photos(), ["C:/other/1.cr3"]);
}

#[test]
fn hold_all_holds_everything_until_release() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.submit(ONE_RAW, stars(1));
    rig.coordinator.submit(TWO_RAW, stars(2));
    assert_eq!(rig.runner.pending(), 0);
    rig.coordinator.release();
    assert_eq!(rig.runner.pending(), 1);
    rig.settle();
    assert_eq!(rig.writer.photos(), [ONE_RAW, TWO_RAW]);
}

#[test]
fn a_hold_replaces_the_earlier_one() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.hold_for(TWO_RAW);
    rig.coordinator.submit(ONE_RAW, stars(1));
    assert_eq!(rig.runner.pending(), 1, "only the base name of the second hold is held");
    rig.settle();
    assert_eq!(rig.writer.photos(), [ONE_RAW]);
}

#[test]
fn release_without_a_waiting_write_starts_no_job() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.release();
    assert_eq!(rig.runner.pending(), 0);
}

#[test]
fn release_does_not_start_a_second_job_while_one_is_queued() {
    let mut rig = Rig::new();
    rig.coordinator.submit(ONE_RAW, stars(1));
    rig.coordinator.release();
    assert_eq!(rig.runner.pending(), 1);
}

// ---- values -----------------------------------------------------------------------------------------------------------------

#[test]
fn a_saved_value_stays_after_the_report_and_a_failed_one_falls_back() {
    let mut rig = Rig::new();
    rig.coordinator.submit(TWO_RAW, stars(2));
    assert!(rig.settle().is_empty());
    assert_eq!(rig.stars(TWO_RAW), Some(2));
    assert_eq!(rig.stars(ONE_RAW), None);

    rig.coordinator.submit("C:/album/fail.cr3", stars(5));
    assert_eq!(rig.stars("C:/album/fail.cr3"), Some(5), "the key shows at once");
    let failures = rig.settle();
    assert_eq!(failures.len(), 1);
    assert_eq!(
        rig.stars("C:/album/fail.cr3"),
        None,
        "a failed write falls back to the saved value"
    );
    assert_eq!(rig.stars(TWO_RAW), Some(2));
}

#[test]
fn every_field_is_kept_apart_and_a_raw_shares_its_values_with_its_jpeg() {
    let mut rig = Rig::new();
    rig.coordinator.submit(ONE_RAW, stars(3));
    rig.coordinator.submit(ONE_JPG, XmpChange::Flag(Flag::Rejected));
    rig.coordinator
        .submit(ONE_RAW, XmpChange::Label(Some(Label::Custom("Mine".to_owned()))));
    rig.settle();
    for photo in [ONE_RAW, ONE_JPG, "C:/ALBUM/1.Jpg"] {
        let value = rig.coordinator.value(photo);
        assert_eq!(value.rating, Rating::new(3), "{photo}");
        assert_eq!(value.flag, Some(Flag::Rejected), "{photo}");
        assert_eq!(value.label, Some(Label::Custom("Mine".to_owned())), "{photo}");
    }
    let other = rig.coordinator.value(TWO_RAW);
    assert_eq!((other.rating, other.flag, other.label), (None, None, None));
}

#[test]
fn a_label_removed_clears_the_saved_label() {
    let mut rig = Rig::new();
    rig.coordinator.submit(ONE_RAW, XmpChange::Label(Some(Label::Blue)));
    rig.settle();
    assert_eq!(rig.coordinator.value(ONE_RAW).label, Some(Label::Blue));
    rig.coordinator.submit(ONE_RAW, XmpChange::Label(None));
    assert_eq!(rig.coordinator.value(ONE_RAW).label, None, "the key shows at once");
    rig.settle();
    assert_eq!(rig.coordinator.value(ONE_RAW).label, None);
}

#[test]
fn what_the_keys_asked_for_shows_over_the_saved_value_in_key_order() {
    let mut rig = Rig::new();
    rig.coordinator.submit(ONE_RAW, stars(1));
    rig.settle();
    rig.coordinator.hold_all();
    rig.coordinator.submit(ONE_RAW, stars(4));
    rig.coordinator.submit(ONE_RAW, XmpChange::Flag(Flag::Picked));
    let value = rig.coordinator.value(ONE_RAW);
    assert_eq!(value.rating, Rating::new(4));
    assert_eq!(value.flag, Some(Flag::Picked));
    assert_eq!(rig.coordinator.value(TWO_RAW).rating, None);
}

#[test]
fn a_failure_with_a_newer_key_for_the_same_slot_is_not_told() {
    let mut rig = Rig::new();
    rig.coordinator.submit("C:/album/fail.cr3", stars(1));
    let older = rig.work();
    rig.coordinator.submit("C:/album/fail.cr3", stars(2));
    for event in older {
        assert!(rig.coordinator.complete(event).is_none());
    }
    // A newer key of another field or another photo does not hide it.
    rig.coordinator.hold_all();
    rig.coordinator
        .submit("C:/album/fail.cr3", XmpChange::Flag(Flag::Picked));
    rig.coordinator.submit("C:/album/fail2.cr3", stars(3));
    rig.coordinator.release();
    let told = rig.settle();
    let mut photos: Vec<_> = told.iter().map(|failed| failed.photo.as_str()).collect();
    photos.sort_unstable();
    assert_eq!(photos, ["C:/album/fail.cr3", "C:/album/fail.cr3", "C:/album/fail2.cr3"]);
}

#[test]
fn a_failure_is_told_when_a_newer_key_is_of_another_field() {
    let mut rig = Rig::new();
    rig.coordinator.submit("C:/album/fail.cr3", stars(1));
    let events = rig.work();
    rig.coordinator.hold_all();
    rig.coordinator
        .submit("C:/album/fail.cr3", XmpChange::Flag(Flag::Picked));
    let told: Vec<_> = events
        .into_iter()
        .filter_map(|event| rig.coordinator.complete(event))
        .collect();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].change, stars(1));
}

#[test]
fn a_failure_is_told_when_a_newer_key_is_of_another_photo() {
    let mut rig = Rig::new();
    rig.coordinator.submit("C:/album/fail.cr3", stars(1));
    let events = rig.work();
    rig.coordinator.hold_all();
    rig.coordinator.submit(TWO_RAW, stars(2));
    let told: Vec<_> = events
        .into_iter()
        .filter_map(|event| rig.coordinator.complete(event))
        .collect();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].photo, "C:/album/fail.cr3");
}

#[test]
fn has_newer_write_needs_the_same_field_and_the_same_sidecar() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.submit(ONE_RAW, stars(1));
    assert!(rig.coordinator.has_newer_write(ONE_RAW, &stars(5)));
    assert!(
        rig.coordinator.has_newer_write(ONE_JPG, &stars(5)),
        "a JPEG shares the sidecar of its RAW"
    );
    assert!(!rig.coordinator.has_newer_write(ONE_RAW, &XmpChange::Flag(Flag::Picked)));
    assert!(!rig.coordinator.has_newer_write(TWO_RAW, &stars(5)));
    assert!(!rig.coordinator.has_newer_write(TWO_RAW, &XmpChange::Flag(Flag::Picked)));
}

#[test]
fn has_writes_for_matches_the_base_name_in_any_case_and_extension() {
    let mut rig = Rig::new();
    assert!(!rig.coordinator.has_writes_for(ONE_RAW));
    rig.coordinator.hold_all();
    rig.coordinator.submit(ONE_RAW, stars(1));
    assert!(rig.coordinator.has_writes_for(ONE_RAW));
    assert!(rig.coordinator.has_writes_for(ONE_JPG));
    assert!(rig.coordinator.has_writes_for("C:/ALBUM/1.JPG"));
    assert!(!rig.coordinator.has_writes_for(TWO_RAW));
    assert!(!rig.coordinator.has_writes_for("C:/album/1x.jpg"));
    assert!(!rig.coordinator.has_writes_for("C:/other/1.jpg"));
    rig.coordinator.release();
    rig.settle();
    assert!(!rig.coordinator.has_writes_for(ONE_RAW));
}

// ---- retarget ---------------------------------------------------------------------------------------------------------------

fn renames(pairs: &[(&str, &str)]) -> PathKeyMap {
    let mut map = PathKeyMap::new();
    for (old, new) in pairs {
        map.insert((*old).to_owned(), (*new).to_owned());
    }
    map
}

#[test]
fn a_waiting_write_follows_a_rename_and_runs_under_the_new_name() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.submit(ONE_RAW, stars(1));
    rig.coordinator.submit(TWO_RAW, stars(2));
    rig.coordinator.retarget(&renames(&[(ONE_RAW, "C:/album/9.cr3")]));
    assert_eq!(
        rig.stars("C:/album/9.cr3"),
        Some(1),
        "what the keys asked for follows too"
    );
    assert_eq!(rig.stars(ONE_RAW), None);
    assert!(rig.coordinator.has_writes_for("C:/album/9.cr3"));
    assert!(!rig.coordinator.has_writes_for(ONE_RAW));
    rig.coordinator.release();
    rig.settle();
    assert_eq!(rig.writer.photos(), ["C:/album/9.cr3", TWO_RAW]);
}

#[test]
fn a_rename_without_waiting_writes_changes_nothing() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.submit(TWO_RAW, stars(2));
    rig.coordinator.retarget(&renames(&[(ONE_RAW, "C:/album/9.cr3")]));
    rig.coordinator.release();
    rig.settle();
    assert_eq!(rig.writer.photos(), [TWO_RAW]);
}

#[test]
fn the_saved_values_of_a_raw_follow_its_rename() {
    let mut rig = Rig::new();
    rig.coordinator.submit(ONE_RAW, stars(3));
    rig.settle();
    rig.coordinator.retarget(&renames(&[(ONE_RAW, "C:/album/9.cr3")]));
    assert_eq!(rig.stars("C:/album/9.cr3"), Some(3));
    assert_eq!(rig.stars(ONE_RAW), None);
}

#[test]
fn the_saved_values_of_a_dng_follow_its_rename() {
    let mut rig = Rig::new();
    rig.coordinator.submit("C:/album/1.dng", stars(4));
    rig.settle();
    rig.coordinator
        .retarget(&renames(&[("C:/album/1.dng", "C:/album/9.dng")]));
    assert_eq!(rig.stars("C:/album/9.dng"), Some(4));
    assert_eq!(rig.stars("C:/album/1.dng"), None);
}

#[test]
fn the_saved_values_stay_when_only_the_jpeg_is_renamed() {
    let mut rig = Rig::new();
    rig.coordinator.submit(ONE_RAW, stars(3));
    rig.settle();
    rig.coordinator.retarget(&renames(&[(ONE_JPG, "C:/album/9.jpg")]));
    assert_eq!(rig.stars(ONE_RAW), Some(3));
    assert_eq!(rig.stars("C:/album/9.jpg"), None);
    // The extension is judged in any case, and for every file of a map.
    rig.coordinator.retarget(&renames(&[
        ("C:/album/1.JPEG", "C:/album/8.JPEG"),
        (ONE_RAW, "C:/album/7.cr3"),
    ]));
    assert_eq!(rig.stars("C:/album/7.cr3"), Some(3));
    assert_eq!(rig.stars(ONE_RAW), None);
}

#[test]
fn retarget_moves_the_values_of_each_renamed_raw() {
    let mut rig = Rig::new();
    rig.coordinator.submit(ONE_RAW, stars(1));
    rig.coordinator.submit(TWO_RAW, stars(2));
    rig.settle();
    rig.coordinator
        .retarget(&renames(&[(ONE_RAW, "C:/album/a.cr3"), (TWO_RAW, "C:/album/b.cr3")]));
    assert_eq!(rig.stars("C:/album/a.cr3"), Some(1));
    assert_eq!(rig.stars("C:/album/b.cr3"), Some(2));
}

// ---- idle waiters -----------------------------------------------------------------------------------------------------------

#[test]
fn waiters_are_handed_out_once_nothing_is_left_to_write() {
    let mut rig = Rig::new();
    let (first, waiter_one) = flag_waiter();
    let (second, waiter_two) = flag_waiter();
    rig.coordinator.hold_all();
    rig.coordinator.submit(ONE_RAW, stars(1));
    rig.coordinator.add_idle_waiter(waiter_one);
    rig.coordinator.add_idle_waiter(waiter_two);
    assert!(
        rig.coordinator.take_idle_waiters().is_empty(),
        "busy: nothing is handed out"
    );
    rig.coordinator.release();
    rig.work()
        .into_iter()
        .for_each(|event| assert!(rig.coordinator.complete(event).is_none()));
    let waiters = rig.coordinator.take_idle_waiters();
    assert_eq!(waiters.len(), 2);
    for waiter in waiters {
        waiter();
    }
    assert!(first.load(Ordering::SeqCst) && second.load(Ordering::SeqCst));
    assert!(
        rig.coordinator.take_idle_waiters().is_empty(),
        "each waiter is handed out once"
    );
}

#[test]
fn waiters_of_an_idle_coordinator_are_handed_out_at_once() {
    let mut rig = Rig::new();
    let (_, waiter) = flag_waiter();
    rig.coordinator.add_idle_waiter(waiter);
    assert_eq!(rig.coordinator.take_idle_waiters().len(), 1);
}

// ---- events and messages ----------------------------------------------------------------------------------------------------

#[test]
fn only_a_written_label_is_reported_as_a_written_label() {
    let mut rig = Rig::new();
    rig.coordinator.submit(ONE_RAW, XmpChange::Label(Some(Label::Green)));
    rig.coordinator.submit(TWO_RAW, stars(1));
    rig.coordinator
        .submit("C:/album/fail.cr3", XmpChange::Label(Some(Label::Red)));
    rig.coordinator.submit("C:/album/3.cr3", XmpChange::Flag(Flag::Picked));
    let events = rig.work();
    let written: Vec<_> = events.iter().map(MetadataEvent::written_label).collect();
    assert_eq!(
        written,
        [
            Some((ONE_RAW.to_owned(), XmpChange::Label(Some(Label::Green)))),
            None,
            None,
            None
        ]
    );
}

#[test]
fn the_debug_text_names_the_types_and_the_unsaved_count() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.submit(ONE_RAW, stars(1));
    rig.coordinator.submit(TWO_RAW, stars(1));
    let text = format!("{:?}", rig.coordinator);
    assert!(text.starts_with("MetadataCoordinator"), "{text}");
    assert!(text.contains("unsaved: 2"), "{text}");

    let file_system: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
    let store = BackupStore::new(Arc::clone(&file_system), PathBuf::from("unused"), 1024);
    let sidecar = SidecarWriter::new(
        Arc::clone(&file_system),
        Arc::new(NoReplace),
        Arc::new(pr_core::abstractions::SystemClock),
        store,
    );
    let writer = SidecarMetadataWriter::new(file_system, sidecar, Box::new(LabelNames::default));
    let text = format!("{writer:?}");
    assert!(text.starts_with("SidecarMetadataWriter"), "{text}");
}

struct NoReplace;

impl pr_core::abstractions::FileReplacer for NoReplace {
    fn is_read_only(&self, _path: &std::path::Path) -> io::Result<bool> {
        Ok(false)
    }

    fn replace(
        &self,
        _target: &std::path::Path,
        _replacement: &std::path::Path,
        _displaced: &std::path::Path,
    ) -> io::Result<()> {
        Err(io::Error::other("unused"))
    }
}

fn not_saved(change: XmpChange, failure: MetadataFailure) -> NotSaved {
    NotSaved {
        photo: "C:/album/IMG_0001.cr3".to_owned(),
        change,
        failure,
        undo: false,
    }
}

fn expected(code: &str, value: ValueText, reason: FeatureText<'_>) -> String {
    let reason = text_for(code, reason);
    text_for(
        code,
        FeatureText::NotSaved {
            value,
            file: "IMG_0001.cr3",
            reason: &reason,
        },
    )
}

/// Every failure with the sentence it must be told with; built anew for each call, as the errors cannot be cloned.
fn failure_cases(code: &str) -> Vec<(MetadataFailure, String)> {
    let kept = PathBuf::from("C:/album/kept.tmp");
    let say = |reason: FeatureText<'_>| expected(code, ValueText::Rating, reason);
    let malformed = XmpError::Malformed.to_string();
    let no_space = io::Error::other("no space").to_string();
    let swap = io::Error::other("swap").to_string();
    let kept_text = kept.display().to_string();
    let not_a_sidecar = SidecarError::NotASidecar.to_string();
    let io_text = SidecarError::Io(io::Error::other("disk")).to_string();
    let folder = io::Error::other("no folder").to_string();
    vec![
        (
            MetadataFailure::Refused(TargetRefusal::LoneJpeg),
            say(FeatureText::LoneJpeg),
        ),
        (
            MetadataFailure::Refused(TargetRefusal::ReadOnlyFormat),
            say(FeatureText::ReadOnlyFormat),
        ),
        (
            MetadataFailure::Refused(TargetRefusal::SidecarOfAnotherImage),
            say(FeatureText::SidecarOfAnotherImage),
        ),
        (
            MetadataFailure::Sidecar(SidecarError::ImageMissing),
            say(FeatureText::PhotoMissing),
        ),
        (
            MetadataFailure::Sidecar(SidecarError::ReadOnly),
            say(FeatureText::ReadOnlySidecar),
        ),
        (
            MetadataFailure::Sidecar(SidecarError::Ambiguous),
            say(FeatureText::AmbiguousSidecar),
        ),
        (
            MetadataFailure::Sidecar(SidecarError::Changed),
            say(FeatureText::SidecarBusy),
        ),
        (
            MetadataFailure::Sidecar(SidecarError::Xmp(XmpError::Malformed)),
            say(FeatureText::BadSidecar { detail: &malformed }),
        ),
        (
            MetadataFailure::Sidecar(SidecarError::Backup(io::Error::other("no space"))),
            say(FeatureText::NoBackup { detail: &no_space }),
        ),
        (
            MetadataFailure::Sidecar(SidecarError::Stranded {
                error: io::Error::other("swap"),
                kept: kept.clone(),
            }),
            say(FeatureText::Stranded {
                kept: &kept_text,
                detail: &swap,
            }),
        ),
        (
            MetadataFailure::Sidecar(SidecarError::NotASidecar),
            say(FeatureText::Failed { detail: &not_a_sidecar }),
        ),
        (
            MetadataFailure::Sidecar(SidecarError::Io(io::Error::other("disk"))),
            say(FeatureText::Failed { detail: &io_text }),
        ),
        (
            MetadataFailure::Folder(io::Error::other("no folder")),
            say(FeatureText::Failed { detail: &folder }),
        ),
        (
            MetadataFailure::Panicked("boom".to_owned()),
            say(FeatureText::Failed { detail: "boom" }),
        ),
    ]
}

#[test]
fn every_failure_has_its_own_sentence_in_both_languages() {
    for code in ["en", "vi"] {
        let mut seen = Vec::new();
        for (index, (failure, wanted)) in failure_cases(code).into_iter().enumerate() {
            let told = not_saved(stars(1), failure).message(code);
            assert_eq!(told, wanted, "case {index} in {code}");
            assert!(told.contains("IMG_0001.cr3"), "{told}");
            assert!(!seen.contains(&told), "two failures share a sentence: {told}");
            seen.push(told);
        }
    }
}

#[test]
fn the_message_names_the_field_and_the_photo() {
    let failure = || MetadataFailure::Refused(TargetRefusal::LoneJpeg);
    for (change, value, word) in [
        (stars(1), ValueText::Rating, "Rating"),
        (XmpChange::Flag(Flag::Picked), ValueText::Flag, "Flag"),
        (XmpChange::Label(None), ValueText::Label, "Colour label"),
    ] {
        let told = not_saved(change, failure()).message("en");
        assert_eq!(told, expected("en", value, FeatureText::LoneJpeg));
        assert!(
            told.starts_with(&format!("{word} of IMG_0001.cr3 was not saved: ")),
            "{told}"
        );
    }
}
