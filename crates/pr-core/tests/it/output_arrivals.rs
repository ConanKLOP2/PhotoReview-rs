//! Which files of a followed folder are reported as arrived, over scripted listings.

use std::time::{Duration, SystemTime};

use pr_core::output::arrivals::{Check, Listed, SETTLE, Tracker};

fn file(name: &str, size: u64) -> Listed {
    Listed {
        name: name.to_owned(),
        size,
        modified: SystemTime::UNIX_EPOCH,
    }
}

fn at(milliseconds: u64) -> Duration {
    Duration::from_millis(milliseconds)
}

fn photo(name: &str) -> Check {
    Check::Photo(name.to_owned())
}

fn tracker() -> Tracker {
    Tracker::new(&[], true, false, false)
}

/// One look, confirming every check as opened.
fn look(tracker: &mut Tracker, listing: &[Listed], milliseconds: u64) -> Vec<Check> {
    let checks = tracker.seen(listing, at(milliseconds), at(milliseconds));
    for check in &checks {
        tracker.opened(check);
    }
    checks
}

#[test]
fn a_growing_file_is_ready_only_700_ms_after_it_stopped_changing() {
    let mut tracker = tracker();
    assert!(look(&mut tracker, &[file("a.jpg", 10)], 0).is_empty());
    assert!(look(&mut tracker, &[file("a.jpg", 20)], 800).is_empty());
    assert!(look(&mut tracker, &[file("a.jpg", 20)], 1499).is_empty());
    assert_eq!(look(&mut tracker, &[file("a.jpg", 20)], 1500), [photo("a.jpg")]);
    assert!(look(&mut tracker, &[file("a.jpg", 20)], 9000).is_empty());
    assert!(look(&mut tracker, &[file("A.JPG", 30)], 10_000).is_empty());
}

#[test]
fn the_wait_runs_from_the_end_of_a_slow_listing_to_the_start_of_a_later_one() {
    let mut tracker = tracker();
    let listing = [file("a.jpg", 10)];
    assert!(tracker.seen(&listing, at(0), at(2000)).is_empty());
    assert!(tracker.seen(&listing, at(2250), at(2260)).is_empty());
    assert!(tracker.seen(&listing, at(2699), at(2900)).is_empty());
    assert_eq!(tracker.seen(&listing, at(2700), at(2701)), [photo("a.jpg")]);
}

#[test]
fn a_new_modification_time_starts_the_wait_again() {
    let mut tracker = tracker();
    let mut touched = file("a.jpg", 10);
    assert!(look(&mut tracker, &[touched.clone()], 0).is_empty());
    touched.modified += Duration::from_secs(1);
    assert!(look(&mut tracker, &[touched.clone()], 700).is_empty());
    assert_eq!(look(&mut tracker, &[touched], 1400), [photo("a.jpg")]);
}

#[test]
fn a_file_that_could_not_be_opened_is_offered_again() {
    let mut tracker = tracker();
    let listing = [file("a.jpg", 10)];
    assert!(tracker.seen(&listing, at(0), at(0)).is_empty());
    assert_eq!(tracker.seen(&listing, at(700), at(700)), [photo("a.jpg")]);
    assert_eq!(tracker.seen(&listing, at(1400), at(1400)), [photo("a.jpg")]);
    tracker.opened(&photo("a.jpg"));
    assert!(tracker.seen(&listing, at(2100), at(2100)).is_empty());
}

#[test]
fn temporary_and_other_names_are_ignored_until_renamed_to_a_photo() {
    let mut tracker = tracker();
    let temporary: Vec<Listed> = [".a.jpg", "~a.jpg", "a.jpg~", "a.jpg.tmp", "a.jpg.part", "a.txt", "jpg"]
        .iter()
        .map(|name| file(name, 10))
        .collect();
    assert!(look(&mut tracker, &temporary, 0).is_empty());
    assert!(look(&mut tracker, &temporary, 700).is_empty());
    assert!(!tracker.busy(at(700)));
    assert!(look(&mut tracker, &[file("a.jpg", 10)], 1400).is_empty());
    assert_eq!(look(&mut tracker, &[file("a.jpg", 10)], 2100), [photo("a.jpg")]);
}

#[test]
fn raw_files_count_only_when_raw_is_enabled() {
    let listing = [file("a.cr2", 10)];
    let mut tracker = Tracker::new(&[], false, false, false);
    assert!(look(&mut tracker, &listing, 0).is_empty());
    assert!(look(&mut tracker, &listing, 700).is_empty());
}

#[test]
fn what_was_there_at_the_start_is_not_reported_until_it_is_gone_and_back() {
    let old = [file("old.jpg", 10)];
    let mut tracker = Tracker::new(&old, true, false, false);
    assert!(!tracker.wants("OLD.jpg"));
    assert!(tracker.wants("new.jpg"));
    assert!(look(&mut tracker, &old, 0).is_empty());
    assert!(look(&mut tracker, &old, 700).is_empty());
    assert!(look(&mut tracker, &[], 1400).is_empty());
    assert!(look(&mut tracker, &old, 2100).is_empty());
    assert_eq!(look(&mut tracker, &old, 2800), [photo("old.jpg")]);
}

#[test]
fn a_file_deleted_before_it_was_ready_is_forgotten() {
    let mut tracker = tracker();
    let listing = [file("a.jpg", 10)];
    assert!(look(&mut tracker, &listing, 0).is_empty());
    assert!(look(&mut tracker, &[], 700).is_empty());
    assert!(!tracker.busy(at(700)));
    assert!(look(&mut tracker, &listing, 1400).is_empty());
    assert_eq!(look(&mut tracker, &listing, 2100), [photo("a.jpg")]);
}

#[test]
fn a_clock_that_steps_back_starts_the_wait_again() {
    let mut tracker = tracker();
    let listing = [file("a.jpg", 10)];
    assert!(look(&mut tracker, &listing, 10_000).is_empty());
    assert!(look(&mut tracker, &listing, 1_000).is_empty());
    assert!(look(&mut tracker, &listing, 1_699).is_empty());
    assert_eq!(look(&mut tracker, &listing, 1_700), [photo("a.jpg")]);
}

#[test]
fn an_empty_file_is_never_ready_and_does_not_ask_for_fast_looks() {
    let mut tracker = tracker();
    let listing = [file("a.jpg", 0)];
    assert!(look(&mut tracker, &listing, 0).is_empty());
    assert!(look(&mut tracker, &listing, 700).is_empty());
    assert!(!tracker.busy(at(700)));
}

#[test]
fn a_file_that_never_becomes_ready_stops_asking_for_fast_looks_after_a_minute() {
    let mut tracker = tracker();
    assert!(tracker.seen(&[file("a.jpg", 10)], at(0), at(0)).is_empty());
    assert!(tracker.busy(at(59_999)));
    assert!(!tracker.busy(at(60_000)));
}

#[test]
fn a_thousand_files_at_once_are_reported_in_listing_order() {
    let mut tracker = tracker();
    let listing: Vec<Listed> = (0..1000).map(|n| file(&format!("IMG_{n:04}.jpg"), 10)).collect();
    assert!(look(&mut tracker, &listing, 0).is_empty());
    let checks = look(&mut tracker, &listing, 700);
    let expected: Vec<Check> = listing.iter().map(|file| photo(&file.name)).collect();
    assert_eq!(checks, expected);
    assert!(!tracker.busy(at(700)));
}

#[test]
fn a_second_burst_reports_only_its_own_files() {
    let mut tracker = tracker();
    let first = [file("a.jpg", 10)];
    let both = [file("a.jpg", 10), file("b.jpg", 10)];
    assert!(look(&mut tracker, &first, 0).is_empty());
    assert_eq!(look(&mut tracker, &first, 700), [photo("a.jpg")]);
    assert!(look(&mut tracker, &both, 5000).is_empty());
    assert_eq!(look(&mut tracker, &both, 5700), [photo("b.jpg")]);
}

#[test]
fn sidecars_follow_their_reported_photo() {
    let mut tracker = Tracker::new(&[file("old.jpg", 10)], true, false, false);
    let listing = [
        file("IMG.xmp", 5),
        file("IMG.CR2.XMP", 5),
        file("IMG.CR2", 10),
        file("IMG.JPG", 10),
        file("old.jpg", 10),
        file("old.xmp", 5),
        file("lonely.xmp", 5),
    ];
    assert!(look(&mut tracker, &listing, 0).is_empty());
    // The photos are reported one by one; their sidecars wait for that.
    assert_eq!(look(&mut tracker, &listing, 700), [photo("IMG.CR2"), photo("IMG.JPG")]);
    assert_eq!(
        look(&mut tracker, &listing, 1400),
        [
            Check::Sidecar("IMG.xmp".to_owned()),
            Check::Sidecar("IMG.CR2.XMP".to_owned()),
        ]
    );
    assert!(look(&mut tracker, &listing, 2100).is_empty());
}

#[test]
fn videos_arrive_only_when_they_are_listed() {
    for video_enabled in [false, true] {
        let mut tracker = Tracker::new(&[], false, false, video_enabled);
        let listing = [file("clip.mp4", 10)];
        tracker.seen(&listing, Duration::ZERO, Duration::ZERO);
        let found = tracker.seen(&listing, SETTLE, SETTLE);

        let expected = video_enabled.then(|| Check::Photo("clip.mp4".to_owned()));
        assert_eq!(found, Vec::from_iter(expected));
    }
}
