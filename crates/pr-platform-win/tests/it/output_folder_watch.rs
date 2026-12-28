//! A followed folder: single looks with a scripted clock, and the watch thread.
#![cfg(windows)]

use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use pr_core::output::arrivals::Check;
use pr_platform_win::output::folder_watch::{FolderLooker, FolderWatch, WatchEvent};
use pr_test_support::TempRoot;

fn look(looker: &mut FolderLooker, seconds: u64) -> Vec<WatchEvent> {
    looker.look(Duration::from_secs(seconds), &AtomicBool::new(false))
}

fn arrived(name: &str) -> WatchEvent {
    WatchEvent::Arrived(Check::Photo(name.to_owned()))
}

#[test]
fn a_new_file_is_reported_once_and_what_was_there_is_not() {
    let root = TempRoot::new("follow-new");
    fs::write(root.join("old.jpg"), b"old").unwrap();
    let mut looker = FolderLooker::new(root.path().to_owned(), false, false, false);
    assert!(look(&mut looker, 0).is_empty());
    fs::write(root.join("new.jpg"), b"new").unwrap();
    assert!(look(&mut looker, 1).is_empty());
    assert!(looker.busy(Duration::from_secs(1)));
    assert_eq!(look(&mut looker, 2), [arrived("new.jpg")]);
    assert!(!looker.busy(Duration::from_secs(2)));
    assert!(look(&mut looker, 3).is_empty());
}

#[test]
fn a_stopped_look_is_not_taken_as_a_listing() {
    let root = TempRoot::new("follow-stopped");
    fs::write(root.join("old.jpg"), b"old").unwrap();
    let mut looker = FolderLooker::new(root.path().to_owned(), false, false, false);
    assert!(looker.look(Duration::ZERO, &AtomicBool::new(true)).is_empty());
    // Still the start of the follow: a file that came meanwhile counts as already there.
    fs::write(root.join("second.jpg"), b"second").unwrap();
    assert!(look(&mut looker, 1).is_empty());
    assert!(look(&mut looker, 2).is_empty());
    assert!(look(&mut looker, 3).is_empty());
}

#[test]
fn a_file_held_without_read_sharing_waits_until_it_is_closed() {
    let root = TempRoot::new("follow-held");
    let mut looker = FolderLooker::new(root.path().to_owned(), false, false, false);
    assert!(look(&mut looker, 0).is_empty());
    let path = root.join("a.jpg");
    fs::write(&path, b"data").unwrap();
    let writer = OpenOptions::new().write(true).share_mode(0).open(&path).unwrap();
    assert!(look(&mut looker, 1).is_empty());
    assert!(look(&mut looker, 2).is_empty());
    drop(writer);
    assert_eq!(look(&mut looker, 3), [arrived("a.jpg")]);
}

#[test]
fn a_missing_folder_fails_once_each_time_it_goes_away() {
    let root = TempRoot::new("follow-gone");
    let folder = root.join("shots");
    let mut looker = FolderLooker::new(folder.clone(), false, false, false);
    let failed = [WatchEvent::Failed(io::ErrorKind::NotFound)];
    assert_eq!(look(&mut looker, 0), failed);
    assert!(look(&mut looker, 5).is_empty());
    fs::create_dir(&folder).unwrap();
    assert!(look(&mut looker, 10).is_empty());
    assert!(!looker.failed());
    fs::remove_dir(&folder).unwrap();
    assert_eq!(look(&mut looker, 15), failed);
    assert!(looker.failed());
}

#[test]
#[ignore = "native: file system notifications"]
fn the_watch_reports_a_new_file_and_stops_at_once() {
    let root = TempRoot::new("follow-thread");
    let mut looker = FolderLooker::new(root.path().to_owned(), false, false, false);
    assert!(look(&mut looker, 0).is_empty());
    let (sender, events) = mpsc::channel();
    let watch = FolderWatch::start(looker, move |event| {
        let _ = sender.send(event);
    })
    .unwrap();
    fs::write(root.join("a.jpg"), b"data").unwrap();
    assert_eq!(events.recv_timeout(Duration::from_secs(30)), Ok(arrived("a.jpg")));
    let stopping = Instant::now();
    drop(watch);
    // Sooner than the next rescan would have woken the thread.
    assert!(stopping.elapsed() < Duration::from_secs(4));
    // The thread is gone, and the callback with it.
    assert_eq!(events.try_recv(), Err(mpsc::TryRecvError::Disconnected));
}
