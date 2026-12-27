//! Rust-only (plan step S10a): a batch of rating changes in `pr_app::coordinators::metadata`: one queue pass, the undo
//! records of the batch, its one retry per record and dropping what still waits. The coordinator runs over a queued
//! runner and a scripted writer: no thread, no file and no wall-clock time.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};

use pr_app::coordinators::metadata::{
    BatchChange, LogUndo, LogUndoResult, MetadataCoordinator, MetadataEvent, MetadataFailure, MetadataWriter, NotSaved,
    UndoRecord, WriteReport, WriteRequest,
};
use pr_app::coordinators::zoom_detail::{BackgroundJob, BackgroundRunner};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::index::{LibraryFollow, LibraryStore, PhotoRecord, SettingsMarks, Shard, Staleness};
use pr_core::library::meta::XmpMeta;
use pr_core::metadata::{Flag, KeywordEdit, Rating, Replaced, SidecarError, XmpChange};
use pr_test_support::{RecordingLog, TempRoot};

// ---- fixture ----------------------------------------------------------------------------------------------------------------

/// Keeps the submitted jobs; the test runs them.
#[derive(Default)]
struct QueuedRunner {
    jobs: Mutex<Vec<BackgroundJob>>,
}

impl QueuedRunner {
    fn run_first(&self) {
        let job = self.jobs.lock().expect("jobs").remove(0);
        job();
    }

    fn queued(&self) -> usize {
        self.jobs.lock().expect("jobs").len()
    }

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

/// One place the writer was asked to write: the file, the value and what it was expected to hold.
type Call = (String, XmpChange, Option<XmpChange>);

/// Answers from `script` in call order (a photo's sidecar before its JPEG); without one, a write replaces a rating of 0.
#[derive(Default)]
struct ScriptedWriter {
    calls: Mutex<Vec<Call>>,
    script: Mutex<VecDeque<Result<Replaced, MetadataFailure>>>,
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
        Ok(replaced(change))
    }

    fn write_places(&self, photo: &str, request: &WriteRequest<'_>) -> WriteReport {
        WriteReport {
            sidecar: request
                .sidecar
                .then(|| self.write(photo, request.change, request.expected)),
            jpeg: request
                .jpeg
                .map(|jpeg| self.write(jpeg.path, jpeg.change, jpeg.expected)),
            rewritten: None,
        }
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

    fn work(&self) -> Vec<MetadataEvent> {
        self.runner.run_all();
        std::mem::take(&mut *self.events.lock().expect("events"))
    }

    fn apply(&mut self, events: Vec<MetadataEvent>) -> Vec<NotSaved> {
        events
            .into_iter()
            .filter_map(|event| self.coordinator.complete(event))
            .collect()
    }

    fn settle(&mut self) -> Vec<NotSaved> {
        let events = self.work();
        self.apply(events)
    }

    fn push(&self, answer: Result<Replaced, MetadataFailure>) {
        self.writer.script.lock().expect("script").push_back(answer);
    }

    fn calls(&self) -> Vec<Call> {
        std::mem::take(&mut *self.writer.calls.lock().expect("calls"))
    }

    fn stars(&self, photo: &str) -> Option<u8> {
        self.coordinator.value(photo).rating.map(Rating::stars)
    }

    fn batch(&mut self, photos: &[&str], value: u8, stamp: u64) {
        let photos: Vec<BatchChange> = photos.iter().map(|photo| alone(photo)).collect();
        self.coordinator.submit_batch(&photos, &stars(value), stamp);
    }

    fn taken(&mut self) -> Vec<UndoRecord> {
        self.coordinator.take_undo_batch().expect("a batch can be undone")
    }
}

fn stars(value: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(value).expect("stars"))
}

fn replaced(change: &XmpChange) -> Replaced {
    Replaced::Value {
        previous: match change {
            XmpChange::Rating(_) => stars(0),
            XmpChange::Flag(_) => XmpChange::Flag(Flag::Unflagged),
            XmpChange::Label(_) => XmpChange::Label(None),
            XmpChange::Keywords(edit) => XmpChange::Keywords(edit.inverse()),
            XmpChange::Text(_) => unreachable!("no test here writes texts"),
        },
        written: change.clone(),
    }
}

fn words(word: &str) -> XmpChange {
    XmpChange::Keywords(KeywordEdit::adding(vec![word.to_owned()]))
}

fn failure() -> MetadataFailure {
    MetadataFailure::Folder(io::Error::other("scripted"))
}

fn alone(photo: &str) -> BatchChange {
    BatchChange {
        photo: photo.to_owned(),
        jpeg: None,
    }
}

fn pair(raw: &str, jpeg: &str) -> BatchChange {
    BatchChange {
        photo: raw.to_owned(),
        jpeg: Some(jpeg.to_owned()),
    }
}

fn photos(records: &[UndoRecord]) -> Vec<&str> {
    records.iter().map(|record| record.photo.as_str()).collect()
}

fn called(calls: &[Call]) -> Vec<&str> {
    calls.iter().map(|call| call.0.as_str()).collect()
}

const ONE: &str = "C:/album/1.cr3";
const ONE_JPEG: &str = "C:/album/1.jpg";
const TWO: &str = "C:/album/2.cr3";
const TWO_JPEG: &str = "C:/album/2.jpg";
const THREE: &str = "C:/album/3.cr3";
// A DNG keeps its extension in `metadata_key`, so its JPEG shows values under another key.
const DNG: &str = "C:/album/4.dng";
const DNG_JPEG: &str = "C:/album/4.jpg";

// ---- the queue --------------------------------------------------------------------------------------------------------------

#[test]
fn a_batch_starts_one_job_that_writes_every_photo_in_order() {
    let mut rig = Rig::new();
    rig.batch(&[ONE, TWO, THREE], 4, 7);
    assert_eq!(rig.runner.queued(), 1);
    assert!(rig.coordinator.is_busy());
    assert_eq!(rig.stars(THREE), Some(4), "shown before it is written");
    assert!(rig.settle().is_empty());
    assert_eq!(called(&rig.calls()), [ONE, TWO, THREE]);
    assert!(!rig.coordinator.is_busy());
    assert_eq!(rig.stars(ONE), Some(4));
}

#[test]
fn an_empty_batch_starts_nothing_and_keeps_the_older_undo() {
    let mut rig = Rig::new();
    rig.coordinator.submit_stamped(ONE, stars(1), 3);
    assert!(rig.settle().is_empty());
    rig.batch(&[], 4, 7);
    assert_eq!(rig.runner.queued(), 0);
    assert_eq!(rig.coordinator.undo_stamp(), Some(3));
}

#[test]
fn a_batch_replaces_what_waits_for_the_same_photo_and_field_only() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.submit("C:/ALBUM/1.CR3", stars(1));
    rig.coordinator.submit(ONE, XmpChange::Flag(Flag::Picked));
    rig.coordinator.submit(THREE, stars(2));
    rig.batch(&[ONE, TWO], 4, 7);
    rig.coordinator.release();
    assert!(rig.settle().is_empty());
    let written: Vec<_> = rig.calls().into_iter().map(|call| (call.0, call.1)).collect();
    assert_eq!(
        written,
        [
            (ONE.to_owned(), XmpChange::Flag(Flag::Picked)),
            (THREE.to_owned(), stars(2)),
            (ONE.to_owned(), stars(4)),
            (TWO.to_owned(), stars(4)),
        ]
    );
}

#[test]
fn a_photo_named_twice_in_a_batch_is_written_once() {
    let mut rig = Rig::new();
    rig.batch(&[ONE, TWO, "C:/ALBUM/1.CR3"], 4, 7);
    assert!(rig.settle().is_empty());
    assert_eq!(called(&rig.calls()), [TWO, "C:/ALBUM/1.CR3"]);
}

#[test]
fn waiting_values_are_shown_for_both_files_of_a_pair_and_follow_a_rename() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.submit_batch(&[pair(ONE, ONE_JPEG)], &stars(4), 7);
    assert_eq!(rig.stars(ONE), Some(4));
    assert_eq!(rig.stars(ONE_JPEG), Some(4));
    let mut renames = PathKeyMap::new();
    renames.insert(ONE.to_owned(), "C:/album/1b.cr3".to_owned());
    renames.insert(ONE_JPEG.to_owned(), "C:/album/1b.jpg".to_owned());
    rig.coordinator.retarget(&renames);
    assert_eq!(rig.stars("C:/album/1b.jpg"), Some(4));
    assert_eq!(rig.stars(ONE), None);
}

#[test]
fn a_waiting_value_is_shown_for_the_jpeg_of_a_dng_and_follows_a_rename() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.coordinator.submit_batch(&[pair(DNG, DNG_JPEG)], &stars(4), 7);
    assert_eq!(rig.stars(DNG), Some(4));
    assert_eq!(rig.stars(DNG_JPEG), Some(4));
    let mut renames = PathKeyMap::new();
    renames.insert(DNG.to_owned(), "C:/album/4b.dng".to_owned());
    renames.insert(DNG_JPEG.to_owned(), "C:/album/4b.jpg".to_owned());
    rig.coordinator.retarget(&renames);
    assert_eq!(rig.stars("C:/album/4b.jpg"), Some(4));
    assert_eq!(rig.stars(DNG_JPEG), None);
}

// ---- the undo of a batch ----------------------------------------------------------------------------------------------------

#[test]
fn a_batch_leaves_one_record_per_photo_that_only_the_batch_call_takes() {
    let mut rig = Rig::new();
    rig.batch(&[ONE, TWO, THREE], 4, 7);
    assert_eq!(rig.coordinator.undo_stamp(), None, "nothing is written yet");
    assert!(rig.settle().is_empty());
    assert_eq!(rig.coordinator.undo_stamp(), Some(7));
    assert!(rig.coordinator.take_undo().is_none());
    let records = rig.taken();
    assert_eq!(photos(&records), [ONE, TWO, THREE]);
    for record in &records {
        assert_eq!((record.stamp, &record.written), (7, &stars(4)));
        assert_eq!(record.previous, Some(stars(0)));
    }
    assert_eq!(rig.coordinator.undo_stamp(), None);
    assert!(rig.coordinator.take_undo_batch().is_none(), "one level only");
}

#[test]
fn a_batch_of_one_photo_is_still_a_batch_and_one_change_is_not() {
    let mut rig = Rig::new();
    rig.batch(&[ONE], 4, 7);
    assert!(rig.settle().is_empty());
    assert!(rig.coordinator.take_undo().is_none());
    assert_eq!(rig.taken().len(), 1);
    rig.coordinator.submit_stamped(ONE, stars(2), 8);
    assert!(rig.settle().is_empty());
    assert!(rig.coordinator.take_undo_batch().is_none());
    assert_eq!(rig.coordinator.take_undo().expect("record").stamp, 8);
}

#[test]
fn a_photo_that_failed_or_did_not_change_is_not_part_of_the_undo() {
    let mut rig = Rig::new();
    rig.push(Err(failure()));
    rig.push(Ok(Replaced::Nothing));
    rig.batch(&[ONE, TWO, THREE], 4, 7);
    assert_eq!(rig.settle().len(), 1);
    assert_eq!(photos(&rig.taken()), [THREE]);
}

#[test]
fn a_batch_that_changed_nothing_leaves_the_older_undo() {
    let mut rig = Rig::new();
    rig.coordinator.submit_stamped(THREE, stars(1), 3);
    assert!(rig.settle().is_empty());
    rig.push(Ok(Replaced::Nothing));
    rig.batch(&[ONE], 4, 7);
    assert!(rig.settle().is_empty());
    assert_eq!(rig.coordinator.undo_stamp(), Some(3));
}

#[test]
fn the_newer_of_a_change_and_a_batch_is_on_offer_whichever_reports_last() {
    // The change is newer and reports first.
    let mut rig = Rig::new();
    rig.batch(&[ONE, TWO], 4, 7);
    rig.coordinator.submit_stamped(THREE, stars(2), 8);
    let mut events = rig.work();
    let single = events.pop().expect("single");
    assert!(rig.apply(vec![single]).is_empty());
    assert!(rig.apply(events).is_empty());
    assert!(rig.coordinator.take_undo_batch().is_none());
    assert_eq!(rig.coordinator.take_undo().expect("record").photo, THREE);

    // The batch is newer and reports first.
    let mut rig = Rig::new();
    rig.coordinator.submit_stamped(THREE, stars(2), 8);
    rig.batch(&[ONE, TWO], 4, 9);
    let mut events = rig.work();
    let single = events.remove(0);
    assert!(rig.apply(events).is_empty());
    assert!(rig.apply(vec![single]).is_empty());
    assert_eq!(rig.coordinator.undo_stamp(), Some(9));
    assert_eq!(photos(&rig.taken()), [ONE, TWO]);
}

#[test]
fn a_second_batch_replaces_the_first_one() {
    let mut rig = Rig::new();
    rig.batch(&[ONE, TWO], 4, 7);
    rig.batch(&[THREE], 2, 8);
    assert!(rig.settle().is_empty());
    assert_eq!(rig.coordinator.undo_stamp(), Some(8));
    assert_eq!(photos(&rig.taken()), [THREE]);
}

#[test]
fn a_record_keeps_both_places_and_its_undo_writes_both_back() {
    let mut rig = Rig::new();
    rig.coordinator.submit_batch(&[pair(ONE, ONE_JPEG)], &stars(4), 7);
    assert!(rig.settle().is_empty());
    let records = rig.taken();
    assert_eq!(records[0].jpeg_path(), Some(ONE_JPEG));
    rig.calls();
    rig.coordinator.submit_undo_batch(&records);
    assert!(rig.settle().is_empty());
    assert_eq!(
        rig.calls(),
        [
            (ONE.to_owned(), stars(0), Some(stars(4))),
            (ONE_JPEG.to_owned(), stars(0), Some(stars(4))),
        ]
    );
    assert_eq!(rig.coordinator.undo_stamp(), None, "an undo is not itself undone");
}

#[test]
fn a_place_without_an_old_value_is_left_out_of_the_record() {
    let mut rig = Rig::new();
    rig.push(Ok(replaced(&stars(4))));
    rig.push(Ok(Replaced::Unknown));
    rig.coordinator.submit_batch(&[pair(ONE, ONE_JPEG)], &stars(4), 7);
    assert!(rig.settle().is_empty());
    let records = rig.taken();
    assert_eq!(records[0].jpeg_path(), None);
    assert_eq!(records[0].previous, Some(stars(0)));
}

#[test]
fn a_record_without_any_old_value_is_returned_but_not_written() {
    let mut rig = Rig::new();
    rig.push(Ok(Replaced::Unknown));
    rig.batch(&[ONE, TWO], 4, 7);
    assert!(rig.settle().is_empty());
    let records = rig.taken();
    assert_eq!(photos(&records), [ONE, TWO]);
    assert_eq!(records[0].previous, None);
    rig.calls();
    rig.coordinator.submit_undo_batch(&records);
    assert!(rig.settle().is_empty());
    assert_eq!(called(&rig.calls()), [TWO]);
}

#[test]
fn a_batch_pressed_again_after_a_jpeg_failed_is_undone_in_both_places() {
    let mut rig = Rig::new();
    let both = [pair(ONE, ONE_JPEG)];
    rig.push(Ok(replaced(&stars(4))));
    rig.push(Err(failure()));
    rig.coordinator.submit_batch(&both, &stars(4), 7);
    assert_eq!(rig.settle().len(), 1);
    rig.push(Ok(Replaced::Nothing));
    rig.coordinator.submit_batch(&both, &stars(4), 8);
    assert!(rig.settle().is_empty());
    let records = rig.taken();
    assert_eq!(records.len(), 1);
    rig.calls();
    rig.coordinator.submit_undo_batch(&records);
    assert!(rig.settle().is_empty());
    assert_eq!(called(&rig.calls()), [ONE, ONE_JPEG]);
}

#[test]
fn each_failed_undo_of_a_batch_is_offered_once_more_and_together() {
    let mut rig = Rig::new();
    rig.batch(&[ONE, TWO, THREE], 4, 7);
    assert!(rig.settle().is_empty());
    let records = rig.taken();
    rig.push(Ok(replaced(&stars(0))));
    rig.push(Err(failure()));
    rig.push(Err(failure()));
    rig.coordinator.submit_undo_batch(&records);
    assert_eq!(rig.runner.queued(), 1);
    let told = rig.settle();
    assert_eq!(told.len(), 2);
    assert!(told.iter().all(|one| one.undo));
    assert_eq!(rig.coordinator.undo_stamp(), Some(7));
    let again = rig.taken();
    assert_eq!(photos(&again), [TWO, THREE]);
    assert_eq!(again[0].written, stars(4));
    assert_eq!(again[0].previous, Some(stars(0)));

    rig.push(Err(failure()));
    rig.push(Err(failure()));
    rig.coordinator.submit_undo_batch(&again);
    assert_eq!(rig.settle().len(), 2);
    assert_eq!(rig.coordinator.undo_stamp(), None, "no third attempt");
}

#[test]
fn every_record_of_a_written_batch_follows_a_rename() {
    let mut rig = Rig::new();
    rig.coordinator
        .submit_batch(&[alone(ONE), pair(TWO, TWO_JPEG)], &stars(4), 7);
    assert!(rig.settle().is_empty());
    let mut renames = PathKeyMap::new();
    renames.insert(TWO.to_owned(), "C:/album/2b.cr3".to_owned());
    renames.insert(TWO_JPEG.to_owned(), "C:/album/2b.jpg".to_owned());
    rig.coordinator.retarget(&renames);
    let records = rig.taken();
    assert_eq!(photos(&records), [ONE, "C:/album/2b.cr3"]);
    assert_eq!(records[1].jpeg_path(), Some("C:/album/2b.jpg"));
}

#[test]
fn a_replaced_record_follows_a_rename_made_while_its_batch_is_pressed_again() {
    let mut rig = Rig::new();
    let both = [pair(ONE, ONE_JPEG), pair(TWO, TWO_JPEG)];
    for _ in &both {
        rig.push(Ok(replaced(&stars(4))));
        rig.push(Err(failure()));
    }
    rig.coordinator.submit_batch(&both, &stars(4), 7);
    assert_eq!(rig.settle().len(), 2);

    // The first photo reports, so the old records are set aside; the second one still waits while it is renamed.
    rig.coordinator.hold_for(TWO);
    rig.push(Ok(Replaced::Nothing));
    rig.push(Ok(replaced(&stars(4))));
    rig.coordinator.submit_batch(&both, &stars(4), 8);
    assert!(rig.settle().is_empty());
    let mut renames = PathKeyMap::new();
    renames.insert(TWO.to_owned(), "C:/album/2b.cr3".to_owned());
    renames.insert(TWO_JPEG.to_owned(), "C:/album/2b.jpg".to_owned());
    rig.coordinator.retarget(&renames);
    rig.push(Ok(Replaced::Nothing));
    rig.push(Ok(replaced(&stars(4))));
    rig.coordinator.release();
    assert!(rig.settle().is_empty());

    let records = rig.taken();
    rig.calls();
    rig.coordinator.submit_undo_batch(&records);
    assert!(rig.settle().is_empty());
    assert_eq!(
        called(&rig.calls()),
        [ONE, ONE_JPEG, "C:/album/2b.cr3", "C:/album/2b.jpg"]
    );
}

// ---- dropping what waits ------------------------------------------------------------------------------------------------------

#[test]
fn cancelling_drops_the_waiting_changes_of_that_stamp_only() {
    let mut rig = Rig::new();
    rig.coordinator.hold_all();
    rig.batch(&[ONE, TWO], 4, 7);
    rig.coordinator.submit_stamped(THREE, stars(2), 8);
    assert_eq!(rig.coordinator.cancel_waiting(7), [ONE, TWO]);
    assert_eq!(rig.stars(ONE), None, "what was never written is not shown");
    assert!(rig.coordinator.is_busy());
    rig.coordinator.release();
    assert!(rig.settle().is_empty());
    assert_eq!(called(&rig.calls()), [THREE]);
    assert!(!rig.coordinator.is_busy());
    assert!(rig.coordinator.cancel_waiting(8).is_empty(), "written already");
}

#[test]
fn a_cancelled_undo_stays_on_offer() {
    let mut rig = Rig::new();
    rig.coordinator
        .submit_batch(&[pair(ONE, ONE_JPEG), alone(TWO)], &stars(4), 7);
    assert!(rig.settle().is_empty());
    let records = rig.taken();
    rig.calls();
    rig.coordinator.hold_all();
    rig.coordinator.submit_undo_batch(&records);
    assert_eq!(rig.coordinator.cancel_waiting(7), [ONE, TWO]);
    rig.coordinator.release();
    assert!(rig.settle().is_empty());
    assert!(rig.calls().is_empty());
    let again = rig.taken();
    assert_eq!(photos(&again), [ONE, TWO]);
    assert_eq!(again[0].jpeg_path(), Some(ONE_JPEG));
    assert_eq!(again[0].written, stars(4));
    assert_eq!(again[0].previous, Some(stars(0)));
}

#[test]
fn a_failed_rating_leaves_the_library_record_and_a_written_one_patches_it() {
    let temp = TempRoot::new("rating-library");
    let folder = temp.join("photos").to_string_lossy().into_owned();
    let photo = temp.join("photos").join("a.jpg").to_string_lossy().into_owned();
    let store = Arc::new(LibraryStore::new(
        Arc::new(PhysicalFileSystem),
        Arc::new(RecordingLog::new()),
        temp.join("library.json"),
        temp.join("library-index"),
    ));
    store.add_root(&folder).expect("root");
    let mut record = PhotoRecord::unread("a.jpg".to_owned(), None);
    record.set_read(None, &XmpMeta::default());
    let shard = Shard {
        folder: folder.clone(),
        marks: SettingsMarks::default(),
        stale: Staleness::default(),
        changes: 0,
        photos: vec![record],
    };
    store.write_shard(&shard).expect("shard");
    let follow = Arc::new(LibraryFollow::new(Arc::clone(&store)));
    let mut rig = Rig::new();
    rig.coordinator.set_library_follow(Arc::clone(&follow));
    let rating = || {
        let shard = store.read_shard(&folder).expect("read").expect("shard");
        shard.photos[0].meta().xmp.ready().expect("read").rating.value()
    };

    rig.push(Err(failure()));
    rig.coordinator.submit(&photo, stars(4));
    rig.settle();
    assert!(!follow.is_outstanding());
    follow.flush();
    assert_eq!(rating(), 0);

    rig.coordinator.submit(&photo, stars(4));
    rig.settle();
    assert_eq!(rating(), 0, "written at the next flush");
    follow.flush();
    assert_eq!(rating(), 4);
}

/// The index of the folder `photos` of a fresh root, holding `names` as read, and the library that follows it.
fn library_of(temp: &TempRoot, names: &[&str]) -> (Arc<LibraryStore>, Arc<LibraryFollow>, String) {
    let folder = temp.join("photos").to_string_lossy().into_owned();
    let store = Arc::new(LibraryStore::new(
        Arc::new(PhysicalFileSystem),
        Arc::new(RecordingLog::new()),
        temp.join("library.json"),
        temp.join("library-index"),
    ));
    store.add_root(&folder).expect("root");
    let photos = names
        .iter()
        .map(|name| {
            let mut record = PhotoRecord::unread((*name).to_owned(), None);
            record.set_read(None, &XmpMeta::default());
            record
        })
        .collect();
    let shard = Shard {
        folder: folder.clone(),
        marks: SettingsMarks::default(),
        stale: Staleness::default(),
        changes: 0,
        photos,
    };
    store.write_shard(&shard).expect("shard");
    let follow = Arc::new(LibraryFollow::new(Arc::clone(&store)));
    (store, follow, folder)
}

#[test]
fn the_write_job_leaves_the_mark_to_a_job_of_its_own() {
    let temp = TempRoot::new("rating-mark-job");
    let (store, follow, folder) = library_of(&temp, &["a.jpg"]);
    let photo = temp.join("photos").join("a.jpg").to_string_lossy().into_owned();
    let mut rig = Rig::new();
    rig.coordinator.set_library_follow(follow);
    let pending = || store.read_shard(&folder).expect("read").expect("shard").stale.pending;

    rig.coordinator.submit(&photo, stars(4));
    rig.runner.run_first();
    assert_eq!(pending(), 0, "the write job touched no index file");
    assert_eq!(rig.runner.queued(), 1);

    rig.settle();
    assert_eq!(pending(), 1);
}

#[test]
fn a_write_of_unknown_outcome_makes_the_library_record_unread() {
    let temp = TempRoot::new("rating-doubted");
    let (store, follow, folder) = library_of(&temp, &["a.cr3", "a.jpg"]);
    let raw = temp.join("photos").join("a.cr3").to_string_lossy().into_owned();
    let jpeg = temp.join("photos").join("a.jpg").to_string_lossy().into_owned();
    let mut rig = Rig::new();
    rig.coordinator.set_library_follow(Arc::clone(&follow));

    // The sidecar fails, the JPEG is saved.
    rig.push(Err(failure()));
    rig.coordinator.submit_batch(&[pair(&raw, &jpeg)], &stars(4), 1);
    rig.settle();
    follow.flush();

    let shard = store.read_shard(&folder).expect("read").expect("shard");
    assert!(shard.photos.iter().all(PhotoRecord::is_unread));
}

#[test]
fn a_batch_with_keywords_per_photo_is_undone_as_one() {
    let mut rig = Rig::new();
    let changes = [
        (alone(ONE), words("sea")),
        (alone(TWO), words("hill")),
        (alone(THREE), words("town")),
    ];
    rig.coordinator.submit_batch_each(&changes, 7);
    assert_eq!(rig.runner.queued(), 1);
    assert!(rig.settle().is_empty());
    let written: Vec<_> = rig.calls().into_iter().map(|call| (call.0, call.1)).collect();
    assert_eq!(
        written,
        [
            (ONE.to_owned(), words("sea")),
            (TWO.to_owned(), words("hill")),
            (THREE.to_owned(), words("town")),
        ]
    );

    let records = rig.taken();
    assert_eq!(photos(&records), [ONE, TWO, THREE]);
    rig.coordinator.submit_undo_batch(&records);
    assert!(rig.settle().is_empty());
    let undone: Vec<_> = rig.calls().into_iter().map(|call| (call.0, call.2)).collect();
    assert_eq!(
        undone,
        [
            (ONE.to_owned(), Some(words("sea"))),
            (TWO.to_owned(), Some(words("hill"))),
            (THREE.to_owned(), Some(words("town"))),
        ]
    );
}

#[test]
fn a_batch_with_a_rating_per_photo_is_undone_as_one() {
    let mut rig = Rig::new();
    let changes = [(alone(ONE), stars(1)), (alone(TWO), stars(2)), (alone(THREE), stars(3))];
    rig.coordinator.submit_batch_each(&changes, 7);
    assert!(rig.settle().is_empty());
    assert_eq!(
        (rig.stars(ONE), rig.stars(TWO), rig.stars(THREE)),
        (Some(1), Some(2), Some(3))
    );
    rig.calls();

    let records = rig.taken();
    rig.coordinator.submit_undo_batch(&records);
    assert!(rig.settle().is_empty());
    let undone: Vec<_> = rig.calls().into_iter().map(|call| (call.0, call.1, call.2)).collect();
    assert_eq!(
        undone,
        [
            (ONE.to_owned(), stars(0), Some(stars(1))),
            (TWO.to_owned(), stars(0), Some(stars(2))),
            (THREE.to_owned(), stars(0), Some(stars(3))),
        ]
    );
}

#[test]
fn of_a_photo_rated_twice_in_one_batch_the_last_rating_is_written() {
    let mut rig = Rig::new();
    let changes = [(alone(ONE), stars(1)), (alone(TWO), stars(2)), (alone(ONE), stars(5))];
    rig.coordinator.submit_batch_each(&changes, 7);
    assert!(rig.settle().is_empty());
    let written: Vec<_> = rig.calls().into_iter().map(|call| (call.0, call.1)).collect();
    assert_eq!(written, [(TWO.to_owned(), stars(2)), (ONE.to_owned(), stars(5))]);
}

// ---- undo of recorded changes ---------------------------------------------------------------------------------------

fn recorded(photo: &str, written: u8, previous: u8) -> LogUndo {
    LogUndo {
        photo: photo.to_owned(),
        written: stars(written),
        previous: stars(previous),
    }
}

fn outcomes(events: &[MetadataEvent]) -> Vec<(usize, LogUndoResult)> {
    events.iter().filter_map(MetadataEvent::log_undo).collect()
}

#[test]
fn a_recorded_undo_writes_the_sidecar_only_while_it_holds_what_was_written() {
    let mut rig = Rig::new();
    rig.coordinator.submit_stamped(ONE, stars(2), 1);
    rig.settle();
    rig.calls();

    rig.coordinator.submit_log_undo(&[recorded(ONE, 4, 3)], 9);
    let events = rig.work();

    assert_eq!(outcomes(&events), [(0, LogUndoResult::Undone)]);
    assert_eq!(rig.calls(), [(ONE.to_owned(), stars(3), Some(stars(4)))]);
    assert!(rig.apply(events).is_empty());
    assert_eq!(
        rig.coordinator.undo_stamp(),
        Some(1),
        "the user's own change stays on offer"
    );
}

#[test]
fn a_failed_recorded_undo_is_counted_and_never_offered() {
    let mut rig = Rig::new();
    rig.push(Err(MetadataFailure::Sidecar(SidecarError::NotExpected)));
    rig.push(Err(MetadataFailure::Sidecar(SidecarError::ImageMissing)));
    rig.push(Err(MetadataFailure::Sidecar(SidecarError::Changed)));

    rig.coordinator
        .submit_log_undo(&[recorded(ONE, 5, 0), recorded(TWO, 5, 0), recorded(THREE, 5, 0)], 9);
    let events = rig.work();

    assert_eq!(
        outcomes(&events),
        [
            (0, LogUndoResult::Kept),
            (1, LogUndoResult::Missing),
            (2, LogUndoResult::Failed)
        ]
    );
    assert_eq!(rig.apply(events).len(), 3);
    assert_eq!(rig.coordinator.undo_stamp(), None);
}

#[test]
fn a_recorded_undo_and_a_key_of_the_same_value_do_not_replace_each_other() {
    let mut rig = Rig::new();
    rig.coordinator.submit_stamped(ONE, stars(2), 1);
    rig.coordinator.submit_log_undo(&[recorded(ONE, 5, 0)], 9);
    rig.coordinator.submit_stamped(ONE, stars(4), 10);

    let events = rig.work();

    assert_eq!(outcomes(&events), [(0, LogUndoResult::Undone)]);
    assert_eq!(
        events.len(),
        2,
        "the newer key replaced the waiting one, not the recorded undo"
    );
}

#[test]
fn a_cancelled_recorded_undo_is_not_offered() {
    let mut rig = Rig::new();
    rig.coordinator.submit_log_undo(&[recorded(ONE, 5, 0)], 9);

    rig.coordinator.cancel_waiting(9);

    assert_eq!(rig.coordinator.undo_stamp(), None);
    assert!(!rig.coordinator.is_busy());
}
