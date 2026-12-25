//! Rust-only: the load of a list of photos from any number of folders (`CatalogSource::List`).

use crate::common::folder_load_harness as harness;

use harness::*;

/// The one `on_list_ready` of the list titled "picked": the count and the report.
fn ready(env: &Env) -> (i32, ListReport) {
    let found: Vec<(i32, ListReport)> = env
        .sink
        .calls
        .iter()
        .filter_map(|call| match call {
            Call::ListReady { title, count, report } if title == "picked" => Some((*count, *report)),
            _ => None,
        })
        .collect();
    assert_eq!(found.len(), 1);
    found[0]
}

fn log_of(log: &Mutex<Vec<String>>) -> Vec<String> {
    log.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

#[test]
fn a_list_shows_only_the_listed_photos_and_lists_each_folder_once() {
    let mut env = Env::new();
    env.add("C:\\one\\b.jpg", 4);
    env.add("C:\\one\\other.jpg", 4);
    env.add("C:\\two\\a.jpg", 4);

    // The settings store has already used the file system: only what the list load adds counts.
    let per_file = env.fs.per_file_calls();
    let text_reads = env.fs.inner.count(FsOp::ReadText);

    env.open_list(&["C:\\one\\b.jpg", "C:\\two\\a.jpg", "c:\\ONE\\B.JPG"], None);
    env.pump();

    assert_eq!(env.paths(), ["C:\\two\\a.jpg", "C:\\one\\b.jpg"]);
    assert_eq!(ready(&env), (2, ListReport::default()));
    assert_eq!(log_of(&env.fs.listing_log), ["C:\\one", "C:\\two"]);
    assert_eq!(env.sink.presented().len(), 1);
    // No file is opened or stat'ed, and there is no session, Explorer query or probe.
    assert_eq!(env.fs.per_file_calls(), per_file);
    assert!(env.sink.sessions.is_empty());
    assert_eq!(env.fs.inner.count(FsOp::ReadText), text_reads);
    assert_eq!(
        *env.port.submitted.lock().unwrap_or_else(PoisonError::into_inner),
        vec![WorkerLane::Scan]
    );
    assert!(!env.coordinator.probe_pending());
    assert_eq!(env.coordinator.phase(), LoadPhase::Idle);
}

#[test]
fn equal_names_are_ordered_by_full_path_whatever_the_list_order() {
    let mut env = Env::new();
    env.set_sort(ImageSortMode::Default);
    env.add("C:\\two\\a.jpg", 4);
    env.add("C:\\one\\a.jpg", 4);
    env.add("C:\\one\\b.jpg", 4);

    env.open_list(&["C:\\two\\a.jpg", "C:\\one\\b.jpg", "C:\\one\\a.jpg"], None);
    env.pump();

    assert_eq!(env.paths(), ["C:\\one\\a.jpg", "C:\\two\\a.jpg", "C:\\one\\b.jpg"]);
}

#[test]
fn the_initial_photo_of_a_list_is_shown_first() {
    let mut env = Env::new();
    env.add("C:\\one\\a.jpg", 4);
    env.add("C:\\one\\b.jpg", 4);

    env.open_list(&["C:\\one\\a.jpg", "C:\\one\\b.jpg"], Some("C:\\one\\b.jpg"));
    env.pump();

    assert_eq!(env.catalog.current_index(), 1);
    assert_eq!(env.sink.presented().first().map(|p| p.0), Some(1));
}

#[test]
fn folders_with_the_same_name_inside_do_not_pair_with_each_other() {
    let mut env = Env::new();
    env.set_raw(true, RawPairMode::PreferJpeg);
    env.add("C:\\x\\shoot\\a.jpg", 4);
    env.add("C:\\y\\shoot\\a.cr2", 3);

    env.open_list(&["C:\\x\\shoot\\a.jpg", "C:\\y\\shoot\\a.cr2"], None);
    env.pump();

    let entries = env.catalog.entries_snapshot();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|entry| entry.capture_group.is_none()));
}

#[test]
fn a_pair_is_completed_when_one_half_is_listed() {
    for listed in ["C:\\one\\a.jpg", "C:\\one\\a.cr2"] {
        let mut env = Env::new();
        env.set_raw(true, RawPairMode::PreferJpeg);
        env.add("C:\\one\\a.jpg", 4);
        env.add("C:\\one\\a.cr2", 3);
        env.add("C:\\one\\a.xmp", 7);
        env.add("C:\\one\\b.jpg", 4);

        env.open_list(&[listed], Some(listed));
        env.pump();

        let entries = env.catalog.entries_snapshot();
        assert_eq!(entries.len(), 1, "{listed}");
        assert_eq!(entries[0].path(), "C:\\one\\a.jpg");
        let group = entries[0].capture_group.as_ref();
        assert_eq!(group.map(|g| g.raw_path()), Some("C:\\one\\a.cr2"));
        assert_eq!(group.and_then(|g| g.xmp_path()), Some("C:\\one\\a.xmp"));
        assert_eq!(ready(&env), (1, ListReport::default()));
        assert_eq!(env.catalog.current_index(), 0);
    }
}

#[test]
fn separate_mode_shows_only_the_listed_half() {
    let mut env = Env::new();
    env.set_raw(true, RawPairMode::Separate);
    env.add("C:\\one\\a.jpg", 4);
    env.add("C:\\one\\a.cr2", 3);

    env.open_list(&["C:\\one\\a.cr2"], None);
    env.pump();

    assert_eq!(env.paths(), ["C:\\one\\a.cr2"]);
}

// Two JPEGs of one name: the unlisted one must never enter the list, where a file action would reach it. The two
// listed files pair, without the `a.xmp` that the folder view gives to none of the three.
#[test]
fn an_ambiguous_name_adds_no_unlisted_file_to_a_list() {
    let mut env = Env::new();
    env.set_raw(true, RawPairMode::PreferJpeg);
    env.add("C:\\one\\a.jpg", 4);
    env.add("C:\\one\\a.jpeg", 4);
    env.add("C:\\one\\a.cr2", 3);
    env.add("C:\\one\\a.xmp", 7);

    env.open_list(&["C:\\one\\a.jpg", "C:\\one\\a.cr2"], None);
    env.pump();

    let entries = env.catalog.entries_snapshot();
    assert_eq!(env.paths(), ["C:\\one\\a.jpg"]);
    let group = entries[0].capture_group.as_ref();
    assert_eq!(group.map(|g| g.raw_path()), Some("C:\\one\\a.cr2"));
    assert_eq!(group.and_then(|g| g.xmp_path()), None);
    assert_eq!(ready(&env), (1, ListReport::default()));
}

#[test]
fn missing_unsupported_and_offline_photos_are_counted() {
    let mut env = Env::new();
    env.set_raw(false, RawPairMode::Separate);
    env.add("C:\\one\\a.jpg", 4);
    env.add("C:\\one\\a.cr2", 3);

    env.open_list(
        &[
            "C:\\gone\\x.jpg",
            "C:\\one\\a.jpg",
            "C:\\one\\deleted.jpg",
            // RAW support is off.
            "C:\\one\\a.cr2",
            "\\\\dead\\share\\p\\1.jpg",
            "\\\\dead\\share\\p\\2.jpg",
            "\\\\dead\\share\\q\\3.jpg",
        ],
        None,
    );
    env.pump();

    let report = ListReport {
        missing_files: 1,
        unreachable_folders: 3,
        unreachable_files: 4,
        unsupported_files: 1,
    };
    assert_eq!(ready(&env), (1, report));
    assert!(env.sink.failures().is_empty());
    // The dead share is probed for its first folder and its root only; the missing folder on C: does not give up C:.
    let probed = log_of(&env.fs.existence_log);
    assert_eq!(probed.iter().filter(|p| p.starts_with("\\\\dead")).count(), 2);
    assert!(!probed.iter().any(|p| p.ends_with("\\q")));
    assert_eq!(log_of(&env.fs.listing_log), ["C:\\one"]);
}

#[test]
fn a_folder_that_cannot_be_listed_is_counted_and_does_not_fail_the_load() {
    let mut env = Env::new();
    env.add("C:\\one\\a.jpg", 4);
    env.add("C:\\one\\b.jpg", 4);
    *env.fs.fail_listing.lock().unwrap_or_else(PoisonError::into_inner) = Some(io::ErrorKind::PermissionDenied);

    env.open_list(&["C:\\one\\a.jpg", "C:\\one\\b.jpg"], None);
    env.pump();

    let report = ListReport {
        unreachable_folders: 1,
        unreachable_files: 2,
        ..ListReport::default()
    };
    assert_eq!(ready(&env), (0, report));
    assert!(env.sink.failures().is_empty());
}

// A listing that stops part-way cannot tell a deleted photo from one it did not reach.
#[test]
fn an_interrupted_listing_counts_absent_photos_as_unreachable_and_reports_the_skip() {
    let mut env = Env::new();
    env.add("C:\\one\\a.jpg", 4);
    let skipped = SkippedEntry {
        path: PathBuf::from("C:\\one"),
        reason: "the listing stopped".to_owned(),
        kind: SkippedKind::ListingInterrupted,
    };
    env.fs
        .skipped_to_report
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(skipped.clone());

    env.open_list(&["C:\\one\\a.jpg", "C:\\one\\unseen.jpg"], None);
    env.pump();

    let report = ListReport {
        unreachable_files: 1,
        ..ListReport::default()
    };
    assert_eq!(ready(&env), (1, report));
    assert_eq!(env.sink.skipped_calls(), [("picked".to_owned(), vec![skipped])]);
}

#[test]
fn a_list_with_nothing_to_show_keeps_what_was_there() {
    let mut env = Env::new();
    env.add("C:\\one\\a.jpg", 4);
    env.open("C:\\one", None);
    env.pump();
    let shown = env.sink.presented().len();

    env.open_list(&["C:\\gone\\x.jpg"], None);
    env.pump();

    let report = ListReport {
        unreachable_folders: 1,
        unreachable_files: 1,
        ..ListReport::default()
    };
    assert_eq!(ready(&env), (0, report));
    assert_eq!(env.paths(), ["C:\\one\\a.jpg"]);
    assert_eq!(env.sink.presented().len(), shown);
}

#[test]
fn a_superseded_list_scan_is_canceled_before_any_listing() {
    let mut env = Env::new();
    env.add("C:\\one\\a.jpg", 4);
    env.add("C:\\two\\b.jpg", 4);

    env.open_list(&["C:\\one\\a.jpg"], None);
    let Some(first) = env.port.take_lane(WorkerLane::Scan) else {
        panic!("no list scan was queued");
    };
    env.open("C:\\two", None);
    let event = first();

    assert!(matches!(
        event,
        FolderLoadEvent::ListScanFinished {
            outcome: Err(ScanFailure::Canceled),
            ..
        }
    ));
    assert!(log_of(&env.fs.listing_log).is_empty());
    assert_eq!(env.deliver(event).step, FolderLoadStep::Ignored);
    env.pump();
    assert_eq!(env.paths(), ["C:\\two\\b.jpg"]);
}

#[test]
fn dispose_cancels_a_running_list_scan() {
    let mut env = Env::new();
    env.add("C:\\one\\a.jpg", 4);
    env.open_list(&["C:\\one\\a.jpg"], None);

    env.coordinator.dispose();
    let event = env.run_held(WorkerLane::Scan);

    assert!(matches!(
        event,
        FolderLoadEvent::ListScanFinished {
            outcome: Err(ScanFailure::Canceled),
            ..
        }
    ));
    assert_eq!(env.deliver(event).step, FolderLoadStep::Ignored);
    assert_eq!(env.catalog.count(), 0);
}
