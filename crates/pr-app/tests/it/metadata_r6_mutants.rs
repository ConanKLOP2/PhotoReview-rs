//! Rust-only: mutation killers for the undo side of `pr_app::coordinators::metadata` (plan PR R6): the undo record, its
//! one retry, `is_final`, the reports of an undo and what a failed undo does to the known values. The coordinator runs
//! over a queued runner and a scripted writer: no thread, no file and no wall-clock time.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};

use pr_app::coordinators::metadata::{
    MetadataCoordinator, MetadataEvent, MetadataFailure, MetadataWriter, NotSaved, UndoRecord,
};
use pr_app::coordinators::zoom_detail::{BackgroundJob, BackgroundRunner};
use pr_app::localization::feature_texts::{FeatureText, ValueText, text_for};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::metadata::{Flag, Label, Rating, Replaced, SidecarError, TargetRefusal, XmpChange, XmpError};

// ---- fixture ----------------------------------------------------------------------------------------------------------------

/// Keeps the submitted jobs; the test runs them.
#[derive(Default)]
struct QueuedRunner {
    jobs: Mutex<Vec<BackgroundJob>>,
}

impl QueuedRunner {
    fn run_all(&self) {
        loop {
            let next = {
                let mut jobs = self.jobs.lock().expect("jobs");
                if jobs.is_empty() {
                    return;
                }
                jobs.remove(0)
            };
            next();
        }
    }
}

impl BackgroundRunner for QueuedRunner {
    fn run(&self, _name: &'static str, job: BackgroundJob) {
        self.jobs.lock().expect("jobs").push(job);
    }
}

/// One call the writer saw.
type Call = (String, XmpChange, Option<XmpChange>);

/// Answers from `script` in call order; without one, a write replaces a rating of 0 (a flag of "not picked") by itself.
#[derive(Default)]
struct ScriptedWriter {
    calls: Mutex<Vec<Call>>,
    script: Mutex<VecDeque<Result<Replaced, MetadataFailure>>>,
}

impl ScriptedWriter {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().expect("calls").clone()
    }

    fn push(&self, answer: Result<Replaced, MetadataFailure>) {
        self.script.lock().expect("script").push_back(answer);
    }
}

fn previous_of(change: &XmpChange) -> XmpChange {
    match change {
        XmpChange::Rating(_) => stars(0),
        XmpChange::Flag(_) => XmpChange::Flag(Flag::Unflagged),
        XmpChange::Label(_) => XmpChange::Label(None),
        XmpChange::Keywords(edit) => XmpChange::Keywords(edit.inverse()),
        XmpChange::Text(_) => unreachable!("no test here writes texts"),
    }
}

impl MetadataWriter for ScriptedWriter {
    fn write(
        &self,
        photo: &str,
        change: &XmpChange,
        expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        self.calls
            .lock()
            .expect("calls")
            .push((photo.to_owned(), change.clone(), expected.cloned()));
        if let Some(answer) = self.script.lock().expect("script").pop_front() {
            return answer;
        }
        Ok(Replaced::Value {
            previous: previous_of(change),
            written: change.clone(),
        })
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

    /// Writes `change` and takes the record that can undo it.
    fn written_and_taken(&mut self, photo: &str, change: XmpChange, stamp: u64) -> UndoRecord {
        self.coordinator.submit_stamped(photo, change, stamp);
        assert!(self.settle().is_empty());
        self.coordinator.take_undo().expect("the write can be undone")
    }
}

fn stars(value: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(value).expect("stars"))
}

const ONE: &str = "C:/album/1.cr3";
const TWO: &str = "C:/album/2.cr3";

fn folder_failure() -> MetadataFailure {
    MetadataFailure::Folder(io::Error::other("scripted"))
}

// ---- the record of the newest write ---------------------------------------------------------------------------------------

#[test]
fn a_write_that_changed_the_file_leaves_a_record_with_everything_an_undo_needs() {
    let mut rig = Rig::new();
    assert_eq!(rig.coordinator.undo_stamp(), None);
    rig.coordinator.submit_stamped(ONE, stars(4), 17);
    assert_eq!(rig.coordinator.undo_stamp(), None, "nothing is written yet");
    assert!(rig.settle().is_empty());
    assert_eq!(rig.coordinator.undo_stamp(), Some(17));
    let record = rig.coordinator.take_undo().expect("record");
    assert_eq!(record.stamp, 17);
    assert_eq!(record.photo, ONE);
    assert_eq!(record.written, stars(4));
    assert_eq!(record.previous, Some(stars(0)));
    assert_eq!(rig.coordinator.undo_stamp(), None, "taken");
    assert!(rig.coordinator.take_undo().is_none(), "one level only");
}

#[test]
fn a_plain_submit_is_stamped_zero() {
    let mut rig = Rig::new();
    rig.coordinator.submit(ONE, stars(1));
    assert!(rig.settle().is_empty());
    assert_eq!(rig.coordinator.undo_stamp(), Some(0));
}

#[test]
fn the_record_keeps_the_text_the_writer_says_it_wrote() {
    let mut rig = Rig::new();
    rig.writer.push(Ok(Replaced::Value {
        previous: XmpChange::Label(None),
        written: XmpChange::Label(Some(Label::Green)),
    }));
    rig.coordinator
        .submit_stamped(ONE, XmpChange::Label(Some(Label::Red)), 3);
    assert!(rig.settle().is_empty());
    let record = rig.coordinator.take_undo().expect("record");
    assert_eq!(
        record.written,
        XmpChange::Label(Some(Label::Green)),
        "the writer's text, not the key's"
    );
    assert_eq!(record.previous, Some(XmpChange::Label(None)));
}

#[test]
fn a_write_that_could_not_replace_the_old_value_is_recorded_without_it() {
    let mut rig = Rig::new();
    rig.writer.push(Ok(Replaced::Unknown));
    rig.coordinator.submit_stamped(ONE, stars(2), 5);
    assert!(rig.settle().is_empty());
    let record = rig.coordinator.take_undo().expect("record");
    assert_eq!(record.previous, None);
    assert_eq!(record.written, stars(2), "the change as it was asked for");
    assert_eq!(record.stamp, 5);
    assert_eq!(rig.stars(ONE), Some(2), "and it is the known value");
}

#[test]
fn a_write_that_changed_nothing_leaves_no_record_but_is_known() {
    let mut rig = Rig::new();
    rig.writer.push(Ok(Replaced::Nothing));
    rig.coordinator.submit_stamped(ONE, stars(2), 5);
    assert!(rig.settle().is_empty());
    assert_eq!(rig.coordinator.undo_stamp(), None);
    assert!(rig.coordinator.take_undo().is_none());
    assert_eq!(rig.stars(ONE), Some(2));
}

#[test]
fn a_failed_write_leaves_no_record() {
    let mut rig = Rig::new();
    rig.writer.push(Err(folder_failure()));
    rig.coordinator.submit_stamped(ONE, stars(2), 5);
    assert_eq!(rig.settle().len(), 1);
    assert_eq!(rig.coordinator.undo_stamp(), None);
}

#[test]
fn the_newer_write_is_the_one_that_can_be_undone() {
    let mut rig = Rig::new();
    rig.coordinator.submit_stamped(ONE, stars(1), 10);
    rig.coordinator.submit_stamped(TWO, stars(2), 11);
    assert!(rig.settle().is_empty());
    assert_eq!(rig.coordinator.undo_stamp(), Some(11));
    let record = rig.coordinator.take_undo().expect("record");
    assert_eq!((record.photo.as_str(), record.written), (TWO, stars(2)));
}

#[test]
fn a_report_that_arrives_late_does_not_replace_the_record_of_a_newer_write() {
    let mut rig = Rig::new();
    rig.coordinator.submit_stamped(ONE, stars(1), 10);
    rig.coordinator.submit_stamped(TWO, stars(2), 11);
    let mut events = rig.work();
    assert_eq!(events.len(), 2);
    let newer = events.pop().expect("newer");
    let older = events.pop().expect("older");
    assert!(rig.coordinator.complete(newer).is_none());
    assert!(rig.coordinator.complete(older).is_none());
    assert_eq!(rig.coordinator.undo_stamp(), Some(11));
    let record = rig.coordinator.take_undo().expect("record");
    assert_eq!(record.photo, TWO);
}

#[test]
fn a_successful_undo_leaves_no_record_and_is_reported_as_undone() {
    let mut rig = Rig::new();
    let record = rig.written_and_taken(ONE, stars(4), 9);
    rig.coordinator.submit_undo(&record, stars(0));
    let events = rig.work();
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event.undone(), Some((ONE, &stars(0))));
    assert_eq!(event.written_value(), Some((ONE.to_owned(), stars(0))));
    let [event] = <[MetadataEvent; 1]>::try_from(events).expect("one");
    assert!(rig.coordinator.complete(event).is_none());
    assert_eq!(rig.coordinator.undo_stamp(), None, "an undo is not itself undone");
    assert_eq!(rig.stars(ONE), Some(0));
    // The writer was asked to write the old value, expecting what the first write left.
    assert_eq!(
        rig.writer.calls(),
        [
            (ONE.to_owned(), stars(4), None),
            (ONE.to_owned(), stars(0), Some(stars(4)))
        ]
    );
}

#[test]
fn an_undo_keeps_the_stamp_of_the_change_it_undoes_in_its_report() {
    let mut rig = Rig::new();
    let record = rig.written_and_taken(ONE, stars(4), 9);
    rig.coordinator.submit_undo(&record, stars(0));
    rig.writer.push(Err(folder_failure()));
    // The failed undo is offered again with the stamp of the change.
    let told = rig.settle();
    assert_eq!(told.len(), 1);
    assert_eq!(rig.coordinator.undo_stamp(), Some(9));
}

#[test]
fn an_ordinary_write_is_not_reported_as_undone_and_a_failed_undo_neither() {
    let mut rig = Rig::new();
    rig.coordinator.submit(ONE, stars(1));
    let events = rig.work();
    assert_eq!(events[0].undone(), None);
    assert_eq!(events[0].written_value(), Some((ONE.to_owned(), stars(1))));
    for event in events {
        rig.coordinator.complete(event);
    }
    let record = rig.coordinator.take_undo().expect("record");
    rig.writer.push(Err(folder_failure()));
    rig.coordinator.submit_undo(&record, stars(0));
    let events = rig.work();
    assert_eq!(events[0].undone(), None, "failed");
    assert_eq!(events[0].written_value(), None, "failed");
}

#[test]
fn only_a_rating_or_a_flag_is_reported_as_a_written_value() {
    let mut rig = Rig::new();
    rig.coordinator.submit(ONE, stars(1));
    rig.coordinator.submit(TWO, XmpChange::Flag(Flag::Picked));
    rig.coordinator
        .submit("C:/album/3.cr3", XmpChange::Label(Some(Label::Red)));
    let written: Vec<_> = rig.work().iter().map(MetadataEvent::written_value).collect();
    assert_eq!(
        written,
        [
            Some((ONE.to_owned(), stars(1))),
            Some((TWO.to_owned(), XmpChange::Flag(Flag::Picked))),
            None
        ]
    );
}

#[test]
fn a_write_that_replaced_nothing_is_reported_as_written() {
    let mut rig = Rig::new();
    rig.writer.push(Ok(Replaced::Nothing));
    rig.writer.push(Ok(Replaced::Unknown));
    rig.coordinator.submit(ONE, stars(1));
    rig.coordinator.submit(TWO, XmpChange::Label(Some(Label::Red)));
    let events = rig.work();
    assert_eq!(events[0].written_value(), Some((ONE.to_owned(), stars(1))));
    assert_eq!(
        events[1].written_label(),
        Some((TWO.to_owned(), XmpChange::Label(Some(Label::Red))))
    );
}

// ---- a failed undo --------------------------------------------------------------------------------------------------------

/// The failed undo of a first write of `ONE`: what the coordinator offers again, and what was told.
fn failed_first_undo(failure: MetadataFailure) -> (Rig, Vec<NotSaved>) {
    let mut rig = Rig::new();
    let record = rig.written_and_taken(ONE, stars(4), 9);
    rig.writer.push(Err(failure));
    rig.coordinator.submit_undo(&record, stars(0));
    let told = rig.settle();
    (rig, told)
}

#[test]
fn an_undo_that_may_succeed_later_is_offered_once_more_as_it_was() {
    let (mut rig, told) = failed_first_undo(folder_failure());
    assert_eq!(told.len(), 1);
    assert!(told[0].undo);
    assert_eq!(told[0].photo, ONE);
    assert_eq!(told[0].change, stars(0));
    assert_eq!(rig.coordinator.undo_stamp(), Some(9));
    let record = rig.coordinator.take_undo().expect("offered again");
    assert_eq!(record.stamp, 9);
    assert_eq!(record.photo, ONE);
    assert_eq!(record.written, stars(4), "still what the file is expected to hold");
    assert_eq!(record.previous, Some(stars(0)), "still what puts it back");
}

#[test]
fn the_second_attempt_that_fails_again_is_not_offered_a_third_time() {
    let (mut rig, _) = failed_first_undo(folder_failure());
    let record = rig.coordinator.take_undo().expect("offered again");
    rig.writer.push(Err(folder_failure()));
    rig.coordinator.submit_undo(&record, stars(0));
    let told = rig.settle();
    assert_eq!(told.len(), 1, "told again");
    assert!(told[0].undo);
    assert_eq!(rig.coordinator.undo_stamp(), None, "the older change is next");
}

#[test]
fn the_second_attempt_that_succeeds_changes_the_file_and_leaves_no_record() {
    let (mut rig, _) = failed_first_undo(folder_failure());
    let record = rig.coordinator.take_undo().expect("offered again");
    rig.coordinator.submit_undo(&record, stars(0));
    assert!(rig.settle().is_empty());
    assert_eq!(rig.coordinator.undo_stamp(), None);
    assert_eq!(rig.stars(ONE), Some(0));
}

#[test]
fn a_fresh_record_is_not_taken_for_a_retry() {
    // An undo of a record that was not offered again fails and is offered (the retry flag is only for the second one).
    let (rig, _) = failed_first_undo(MetadataFailure::Sidecar(SidecarError::Changed));
    assert_eq!(rig.coordinator.undo_stamp(), Some(9));
}

#[test]
fn a_retry_that_is_not_the_newest_attempt_does_not_hide_a_later_first_attempt() {
    // Attempt 1 of a change fails and is offered again; it is retried (seq of the retry is `retrying`). A first attempt
    // of another change then fails: it is still offered, for it is not the retry.
    let mut rig = Rig::new();
    let first = rig.written_and_taken(ONE, stars(4), 9);
    rig.writer.push(Err(folder_failure()));
    rig.coordinator.submit_undo(&first, stars(0));
    assert_eq!(rig.settle().len(), 1);
    let again = rig.coordinator.take_undo().expect("offered again");
    rig.writer.push(Err(folder_failure()));
    rig.coordinator.submit_undo(&again, stars(0));
    assert_eq!(rig.settle().len(), 1);
    assert_eq!(rig.coordinator.undo_stamp(), None);
    let second = rig.written_and_taken(TWO, stars(3), 12);
    rig.writer.push(Err(folder_failure()));
    rig.coordinator.submit_undo(&second, stars(0));
    assert_eq!(rig.settle().len(), 1);
    assert_eq!(rig.coordinator.undo_stamp(), Some(12));
}

fn is_offered_again(failure: MetadataFailure) -> bool {
    let (rig, told) = failed_first_undo(failure);
    assert_eq!(told.len(), 1, "a failed undo is always told");
    rig.coordinator.undo_stamp() == Some(9)
}

#[test]
fn a_failure_that_a_retry_cannot_cure_is_not_offered_again() {
    assert!(!is_offered_again(MetadataFailure::Refused(TargetRefusal::LoneJpeg)));
    assert!(!is_offered_again(MetadataFailure::Refused(
        TargetRefusal::ReadOnlyFormat
    )));
    assert!(!is_offered_again(MetadataFailure::Refused(
        TargetRefusal::SidecarOfAnotherImage
    )));
    assert!(!is_offered_again(MetadataFailure::SettingsNotUnderstood));
    assert!(!is_offered_again(MetadataFailure::Sidecar(SidecarError::NotExpected)));
    assert!(!is_offered_again(MetadataFailure::Sidecar(SidecarError::ImageMissing)));
    assert!(!is_offered_again(MetadataFailure::Sidecar(SidecarError::Xmp(
        XmpError::Malformed
    ))));
}

#[test]
fn a_failure_that_a_retry_may_cure_is_offered_again() {
    assert!(is_offered_again(MetadataFailure::SwitchedOff));
    assert!(is_offered_again(MetadataFailure::Folder(io::Error::other("folder"))));
    assert!(is_offered_again(MetadataFailure::Panicked("boom".to_owned())));
    assert!(is_offered_again(MetadataFailure::Sidecar(SidecarError::ReadOnly)));
    assert!(is_offered_again(MetadataFailure::Sidecar(SidecarError::Ambiguous)));
    assert!(is_offered_again(MetadataFailure::Sidecar(SidecarError::Changed)));
    assert!(is_offered_again(MetadataFailure::Sidecar(SidecarError::NotASidecar)));
    assert!(is_offered_again(MetadataFailure::Sidecar(SidecarError::Backup(
        io::Error::other("backup")
    ))));
    assert!(is_offered_again(MetadataFailure::Sidecar(SidecarError::Io(
        io::Error::other("io")
    ))));
    assert!(is_offered_again(MetadataFailure::Sidecar(SidecarError::Stranded {
        error: io::Error::other("swap"),
        kept: "C:/album/kept.tmp".into(),
    })));
}

#[test]
fn a_failed_undo_does_not_replace_the_record_of_a_newer_write() {
    let mut rig = Rig::new();
    let record = rig.written_and_taken(ONE, stars(4), 9);
    rig.writer.push(Err(folder_failure()));
    rig.coordinator.submit_undo(&record, stars(0));
    rig.coordinator.submit_stamped(TWO, stars(2), 15);
    let mut events = rig.work();
    assert_eq!(events.len(), 2);
    // The write that was accepted after the undo reports first.
    let write = events.pop().expect("write");
    let undo = events.pop().expect("undo");
    assert!(rig.coordinator.complete(write).is_none());
    assert_eq!(rig.coordinator.undo_stamp(), Some(15));
    assert!(rig.coordinator.complete(undo).is_some());
    assert_eq!(rig.coordinator.undo_stamp(), Some(15), "the newer write stays on offer");
}

#[test]
fn a_failed_undo_is_offered_when_an_older_record_is_there() {
    // Reports in order: the older write's record is replaced by the failed undo that came after it.
    let mut rig = Rig::new();
    let record = rig.written_and_taken(ONE, stars(4), 9);
    rig.coordinator.submit_stamped(TWO, stars(2), 8);
    assert!(rig.settle().is_empty());
    assert_eq!(rig.coordinator.undo_stamp(), Some(8));
    rig.writer.push(Err(folder_failure()));
    rig.coordinator.submit_undo(&record, stars(0));
    assert_eq!(rig.settle().len(), 1);
    assert_eq!(
        rig.coordinator.undo_stamp(),
        Some(9),
        "the failed undo is the newer attempt"
    );
}

#[test]
fn a_failed_undo_is_told_although_a_newer_key_waits_for_the_same_field() {
    let mut rig = Rig::new();
    let record = rig.written_and_taken(ONE, stars(4), 9);
    rig.writer.push(Err(folder_failure()));
    rig.coordinator.submit_undo(&record, stars(0));
    let events = rig.work();
    rig.coordinator.submit(ONE, stars(5));
    let told: Vec<_> = events
        .into_iter()
        .filter_map(|event| rig.coordinator.complete(event))
        .collect();
    assert_eq!(told.len(), 1);
    assert!(told[0].undo);
}

#[test]
fn a_failed_ordinary_write_is_still_not_told_when_a_newer_key_waits_for_the_same_field() {
    let mut rig = Rig::new();
    rig.writer.push(Err(folder_failure()));
    rig.coordinator.submit(ONE, stars(1));
    let events = rig.work();
    rig.coordinator.submit(ONE, stars(5));
    let told: Vec<_> = events
        .into_iter()
        .filter_map(|event| rig.coordinator.complete(event))
        .collect();
    assert!(told.is_empty());
}

#[test]
fn a_field_changed_since_makes_the_known_value_unknown() {
    let mut rig = Rig::new();
    let record = rig.written_and_taken(ONE, stars(4), 9);
    assert_eq!(rig.stars(ONE), Some(4));
    rig.writer
        .push(Err(MetadataFailure::Sidecar(SidecarError::NotExpected)));
    rig.coordinator.submit_undo(&record, stars(0));
    assert_eq!(rig.settle().len(), 1);
    assert_eq!(
        rig.stars(ONE),
        None,
        "the value this window knew is not the file's any more"
    );
}

#[test]
fn only_the_unexpected_value_makes_the_known_value_unknown() {
    let mut rig = Rig::new();
    let record = rig.written_and_taken(ONE, stars(4), 9);
    rig.writer.push(Err(MetadataFailure::Sidecar(SidecarError::Changed)));
    rig.coordinator.submit_undo(&record, stars(0));
    assert_eq!(rig.settle().len(), 1);
    assert_eq!(rig.stars(ONE), Some(4));
}

#[test]
fn the_known_value_of_another_photo_stays_when_a_field_was_changed_since() {
    let mut rig = Rig::new();
    rig.coordinator.submit(TWO, stars(2));
    assert!(rig.settle().is_empty());
    let record = rig.written_and_taken(ONE, stars(4), 9);
    rig.writer
        .push(Err(MetadataFailure::Sidecar(SidecarError::NotExpected)));
    rig.coordinator.submit_undo(&record, stars(0));
    assert_eq!(rig.settle().len(), 1);
    assert_eq!(rig.stars(TWO), Some(2));
}

// ---- what is told ----------------------------------------------------------------------------------------------------------

fn not_saved(change: XmpChange, failure: MetadataFailure, undo: bool) -> NotSaved {
    NotSaved {
        photo: "C:/album/IMG_0001.cr3".to_owned(),
        change,
        failure,
        undo,
    }
}

#[test]
fn a_failed_undo_is_told_as_not_undone_in_both_languages() {
    for code in ["en", "vi"] {
        for (change, value) in [
            (stars(1), ValueText::Rating),
            (XmpChange::Flag(Flag::Picked), ValueText::Flag),
            (XmpChange::Label(None), ValueText::Label),
        ] {
            let reason = text_for(code, FeatureText::LoneJpeg);
            let wanted = text_for(
                code,
                FeatureText::NotUndone {
                    value,
                    file: "IMG_0001.cr3",
                    reason: &reason,
                },
            );
            let told = not_saved(change.clone(), MetadataFailure::Refused(TargetRefusal::LoneJpeg), true).message(code);
            assert_eq!(told, wanted);
            let saved = text_for(
                code,
                FeatureText::NotSaved {
                    value,
                    file: "IMG_0001.cr3",
                    reason: &reason,
                },
            );
            assert_eq!(
                not_saved(change, MetadataFailure::Refused(TargetRefusal::LoneJpeg), false).message(code),
                saved
            );
            assert_ne!(wanted, saved);
        }
    }
}

#[test]
fn a_value_changed_since_is_told_with_its_own_sentence() {
    for code in ["en", "vi"] {
        let reason = text_for(code, FeatureText::ChangedSince);
        let wanted = text_for(
            code,
            FeatureText::NotUndone {
                value: ValueText::Rating,
                file: "IMG_0001.cr3",
                reason: &reason,
            },
        );
        let told = not_saved(stars(1), MetadataFailure::Sidecar(SidecarError::NotExpected), true).message(code);
        assert_eq!(told, wanted);
        let other = not_saved(stars(1), MetadataFailure::Sidecar(SidecarError::Changed), true).message(code);
        assert_ne!(told, other);
    }
    assert_eq!(
        not_saved(stars(1), MetadataFailure::Sidecar(SidecarError::NotExpected), true).message("en"),
        "Rating of IMG_0001.cr3 was not undone: the value has been changed since, so it was left as it is."
    );
}

// ---- renames ---------------------------------------------------------------------------------------------------------------

fn renames(pairs: &[(&str, &str)]) -> PathKeyMap {
    let mut map = PathKeyMap::new();
    for (old, new) in pairs {
        map.insert((*old).to_owned(), (*new).to_owned());
    }
    map
}

#[test]
fn the_record_follows_a_rename_of_its_photo() {
    let mut rig = Rig::new();
    rig.coordinator.submit_stamped(ONE, stars(4), 9);
    assert!(rig.settle().is_empty());
    rig.coordinator.retarget(&renames(&[(ONE, "C:/album/1b.cr3")]));
    let record = rig.coordinator.take_undo().expect("record");
    assert_eq!(record.photo, "C:/album/1b.cr3");
    assert_eq!(record.written, stars(4));
}

#[test]
fn the_record_stays_when_another_photo_is_renamed() {
    let mut rig = Rig::new();
    rig.coordinator.submit_stamped(ONE, stars(4), 9);
    assert!(rig.settle().is_empty());
    rig.coordinator.retarget(&renames(&[(TWO, "C:/album/2b.cr3")]));
    assert_eq!(rig.coordinator.take_undo().expect("record").photo, ONE);
}

#[test]
fn the_record_of_a_jpeg_follows_the_raw_it_shares_its_sidecar_with() {
    let mut rig = Rig::new();
    rig.coordinator.submit_stamped("C:/album/1.jpg", stars(4), 9);
    assert!(rig.settle().is_empty());
    // The RAW is renamed alone: the sidecar went with it, and the old name of the JPEG leads there.
    rig.coordinator.retarget(&renames(&[(ONE, "C:/album/1b.cr3")]));
    assert_eq!(rig.coordinator.take_undo().expect("record").photo, "C:/album/1b.cr3");
}

#[test]
fn a_jpeg_renamed_with_its_raw_is_followed_to_its_own_new_name() {
    let mut rig = Rig::new();
    rig.coordinator.submit_stamped("C:/album/1.jpg", stars(4), 9);
    assert!(rig.settle().is_empty());
    rig.coordinator.retarget(&renames(&[
        (ONE, "C:/album/1b.cr3"),
        ("C:/album/1.jpg", "C:/album/1b.jpg"),
    ]));
    assert_eq!(rig.coordinator.take_undo().expect("record").photo, "C:/album/1b.jpg");
}

#[test]
fn a_jpeg_renamed_alone_keeps_its_old_name_for_the_record() {
    let mut rig = Rig::new();
    rig.coordinator.submit_stamped("C:/album/1.jpg", stars(4), 9);
    assert!(rig.settle().is_empty());
    rig.coordinator
        .retarget(&renames(&[("C:/album/1.jpg", "C:/album/9.jpg")]));
    assert_eq!(rig.coordinator.take_undo().expect("record").photo, "C:/album/1.jpg");
}

#[test]
fn a_waiting_write_of_a_jpeg_follows_the_raw_too() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.submit("C:/album/1.jpg", stars(4));
    rig.coordinator.retarget(&renames(&[(ONE, "C:/album/1b.cr3")]));
    rig.coordinator.release();
    assert!(rig.settle().is_empty());
    assert_eq!(rig.writer.calls()[0].0, "C:/album/1b.cr3");
}

// ---- removed photos --------------------------------------------------------------------------------------------------------

#[test]
fn a_removed_photo_loses_its_known_values_and_the_answer_of_a_read_on_its_way() {
    struct Reads;
    impl MetadataWriter for Reads {
        fn write(&self, _: &str, c: &XmpChange, _: Option<&XmpChange>) -> Result<Replaced, MetadataFailure> {
            Ok(Replaced::Value {
                previous: previous_of(c),
                written: c.clone(),
            })
        }

        fn read(&self, _photo: &str) -> Option<pr_core::metadata::XmpMetadata> {
            Some(pr_core::metadata::XmpMetadata {
                rating: Some(Rating::new(5).expect("stars")),
                ..Default::default()
            })
        }
    }
    let runner = Arc::new(QueuedRunner::default());
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let mut coordinator = MetadataCoordinator::new(Arc::new(Reads), runner.clone(), move |event| {
        sink.lock().expect("events").push(event);
    });
    let stars_of = |c: &MetadataCoordinator, photo: &str| c.value(photo).rating.map(Rating::stars);
    let take = || std::mem::take(&mut *events.lock().expect("events"));

    // A read that is on its way when the photo leaves shows another file: its answer is dropped.
    coordinator.request_read(ONE);
    runner.run_all();
    coordinator.forget_removed(ONE);
    for event in take() {
        assert!(coordinator.complete(event).is_none());
    }
    assert_eq!(stars_of(&coordinator, ONE), None);

    // A read asked for after that is of the file that has the name now.
    coordinator.request_read(ONE);
    runner.run_all();
    for event in take() {
        assert!(coordinator.complete(event).is_none());
    }
    assert_eq!(stars_of(&coordinator, ONE), Some(5));

    // The known values go, and a photo that is not known is no trouble.
    coordinator.forget_removed(ONE);
    assert_eq!(stars_of(&coordinator, ONE), None);
    coordinator.forget_removed(TWO);
}

#[test]
fn a_change_that_waits_survives_the_removal_of_its_photo_and_is_still_shown() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.submit(ONE, stars(3));
    rig.coordinator.forget_removed(ONE);
    assert_eq!(rig.stars(ONE), Some(3));
    rig.coordinator.release();
    assert!(rig.settle().is_empty());
    assert_eq!(rig.writer.calls().len(), 1);
}
