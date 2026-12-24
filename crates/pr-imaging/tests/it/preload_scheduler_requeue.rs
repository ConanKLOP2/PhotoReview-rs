//! Port of `tests/PhotoReview.Imaging.Tests/PreloadRequeueTests.cs` (C# baseline d92d6aae, 109 lines): an evicted preview is
//! requeued within the same lifetime; a failed preload is not retried within it. Rust only: a permanent failure is also
//! remembered by the later runs.

use crate::common;

use std::path::Path;

use common::preload_fakes::*;
use pr_core::abstractions::FileSystem;
use pr_imaging::decoder_traits::DecodeError;
use pr_imaging::preload::policy::is_permanent_failure;
use pr_imaging::preload_order::{FORWARD_LOOKAHEAD, PreloadWindow};

const IMAGE_COUNT: usize = 40;
/// Last index of the 32-ahead window around 0: held inside `preload` so the lifetime stays open.
const BLOCKED_INDEX: usize = FORWARD_LOOKAHEAD as usize;

#[test]
fn evicted_preview_is_requeued_within_same_lifetime() {
    // C#: PreloadRequeueTests.EvictedPreview_IsRequeued_WithinSameLifetime
    let fs = fake_fs();
    let entries = entries(&fs, IMAGE_COUNT, "img");
    let target = FakeTarget::new(&fs);
    let gate = Gate::new();
    let blocked = entries[BLOCKED_INDEX].path().to_owned();
    let gate_for_blocked = std::sync::Arc::clone(&gate);
    target.set_on_preload(move |path, token| {
        if path == blocked {
            gated_ignoring_cancel(&gate_for_blocked)(path, token)
        } else {
            Ok(())
        }
    });
    let scheduler = create(
        &target,
        &entries,
        Setup::new(4, PreloadWindow::DEFAULT).full_folder_threshold(1),
    );

    let lifetime = scheduler.preload_around(0);
    assert!(target.wait_started(entries[BLOCKED_INDEX].path()));
    assert_eq!(1, target.started_count(entries[1].path()));
    target.evict(entries[1].path()); // e.g. a compare/zoom decode pushed it out of the LRU
    let _ = scheduler.preload_around(0); // navigation: same lifetime, new order pass
    gate.open();
    assert!(finished(&lifetime));
    assert_eq!(2, target.started_count(entries[1].path()));
    assert!(target.is_cached(entries[1].path()));
}

#[test]
fn failed_preload_is_not_retried_within_same_lifetime() {
    // C#: PreloadRequeueTests.FailedPreload_IsNotRetried_WithinSameLifetime
    let fs = fake_fs();
    let entries = entries(&fs, IMAGE_COUNT, "img");
    let target = FakeTarget::new(&fs);
    let gate = Gate::new();
    let blocked = entries[BLOCKED_INDEX].path().to_owned();
    let failing = entries[2].path().to_owned();
    let gate_for_blocked = std::sync::Arc::clone(&gate);
    target.set_on_preload(move |path, token| {
        if path == blocked {
            gated_ignoring_cancel(&gate_for_blocked)(path, token)
        } else if path == failing {
            Err(DecodeError::Io(io_error(std::io::ErrorKind::Other, "unreadable")))
        } else {
            Ok(())
        }
    });
    let scheduler = create(
        &target,
        &entries,
        Setup::new(4, PreloadWindow::DEFAULT).full_folder_threshold(1),
    );

    let lifetime = scheduler.preload_around(0);
    assert!(target.wait_started(entries[BLOCKED_INDEX].path()));
    let _ = scheduler.preload_around(0);
    gate.open();
    assert!(finished(&lifetime));
    assert_eq!(1, target.started_count(entries[2].path()));
}

// ---- remembered failures across runs (Rust-only, ADR-D-2026-12-24-preload-failure-memory) ----------------------------

/// Images 1..=3 are the window around 0; image 2 fails with `error()` every time it is decoded.
struct Broken {
    fs: std::sync::Arc<pr_test_support::FakeFileSystem>,
    target: std::sync::Arc<FakeTarget>,
    log: std::sync::Arc<CaptureLog>,
    scheduler: pr_imaging::preload::scheduler::PreloadScheduler,
    path: String,
}

impl Broken {
    fn new(error: fn() -> DecodeError) -> Self {
        let fs = fake_fs();
        let entries = entries(&fs, 8, "img");
        let target = FakeTarget::new(&fs);
        let path = entries[2].path().to_owned();
        let failing = path.clone();
        target.set_on_preload(move |candidate, _| if candidate == failing { Err(error()) } else { Ok(()) });
        let log = CaptureLog::new();
        let scheduler = create(&target, &entries, Setup::new(1, PreloadWindow::new(3, 0)).log(&log));
        Self {
            fs,
            target,
            log,
            scheduler,
            path,
        }
    }

    /// One whole run, as after a navigation; the number of decodes of the failing file so far.
    fn run(&self) -> usize {
        assert!(finished(&self.scheduler.preload_around(0)));
        self.target.started_count(&self.path)
    }
}

fn corrupt() -> DecodeError {
    DecodeError::Format {
        message: "corrupt".to_owned(),
    }
}

#[test]
fn permanently_failed_file_is_decoded_and_logged_once_across_runs() {
    let broken = Broken::new(corrupt);
    assert_eq!(1, broken.run());
    assert_eq!(1, broken.run());
    assert_eq!(1, broken.run());
    assert_eq!(1, broken.log.errors().len());
    assert_eq!(
        3,
        broken.target.started().len(),
        "the good neighbours were decoded once each"
    );
}

#[test]
fn missing_codec_file_is_decoded_once_across_runs() {
    let broken = Broken::new(DecodeError::missing_codec);
    assert_eq!(1, broken.run());
    assert_eq!(1, broken.run());
}

#[test]
fn io_and_memory_failures_are_retried_by_the_next_run() {
    let errors: [fn() -> DecodeError; 3] = [
        || DecodeError::Io(io_error(std::io::ErrorKind::Other, "unreadable")),
        DecodeError::memory_admission,
        || DecodeError::OutOfMemory {
            message: "full".to_owned(),
        },
    ];
    for error in errors {
        let broken = Broken::new(error);
        assert_eq!(1, broken.run());
        assert_eq!(2, broken.run(), "{}", error());
    }
}

#[test]
fn changed_file_is_retried_and_remembered_again() {
    let broken = Broken::new(corrupt);
    assert_eq!(1, broken.run());
    broken.fs.add_file(&broken.path, b"a longer image"); // another length: another key
    assert_eq!(2, broken.run());
    assert_eq!(2, broken.run());
}

#[test]
fn a_failed_read_reported_as_invalid_data_is_retried_by_the_next_run() {
    let broken = Broken::new(|| {
        DecodeError::InvalidData {
            message: "x".to_owned(),
        }
        .transient()
    });
    assert_eq!(1, broken.run());
    assert_eq!(2, broken.run());
}

// The folder scan's metadata stays as it was: only the disk tells that the file was written since.
#[test]
fn a_file_written_after_the_scan_is_retried_although_its_entry_is_stale() {
    let fs = fake_fs();
    let entries: std::sync::Arc<[_]> = entries(&fs, 8, "img")
        .iter()
        .map(|entry| {
            let stat = fs.get_file_stat(Path::new(entry.path())).expect("fixture file");
            let length = i64::try_from(stat.length).expect("small fixture");
            entry.with_metadata(length, stat.last_write_utc, None, None)
        })
        .collect();
    let target = FakeTarget::new(&fs);
    let path = entries[2].path().to_owned();
    let failing = path.clone();
    target.set_on_preload(move |candidate, _| if candidate == failing { Err(corrupt()) } else { Ok(()) });
    let scheduler = create(&target, &entries, Setup::new(1, PreloadWindow::new(3, 0)));
    let run = || {
        assert!(finished(&scheduler.preload_around(0)));
        target.started_count(&path)
    };

    assert_eq!(1, run());
    assert_eq!(1, run());
    fs.add_file(&path, b"the rest of the copy arrived");
    assert_eq!(2, run());
    // The entry no longer describes the file, so this failure is not remembered: retried as before.
    assert_eq!(3, run());
}

#[test]
fn clearing_the_warmed_keys_retries_the_failed_file() {
    let broken = Broken::new(corrupt);
    assert_eq!(1, broken.run());
    broken.scheduler.clear_preloaded_keys();
    assert_eq!(2, broken.run());
}

#[test]
fn removing_the_keys_of_the_failed_path_retries_it_and_another_path_does_not() {
    let broken = Broken::new(corrupt);
    assert_eq!(1, broken.run());
    let other = broken.target.key(r"C:\preload-fake\img-1.jpg");
    broken.scheduler.remove_preloaded_keys_for_path(other.path());
    assert_eq!(1, broken.run());
    let own = broken.target.key(&broken.path);
    broken.scheduler.remove_preloaded_keys_for_path(own.path());
    assert_eq!(2, broken.run());
}

#[test]
fn only_failures_of_the_file_itself_are_permanent() {
    let message = || "x".to_owned();
    let com = |hresult: u32| DecodeError::Com {
        hresult: hresult as i32,
        message: message(),
    };
    let permanent = [
        DecodeError::missing_codec(),
        DecodeError::InvalidData { message: message() },
        DecodeError::BadImageFormat { message: message() },
        DecodeError::NotSupported {
            message: message(),
            user_text: None,
            inner_hresult: None,
        },
        DecodeError::not_supported_with_inner_hresult("x", 0x8898_2F60_u32 as i32),
        com(0x8898_2F07),
        com(0x8898_2F60),
        com(0x8898_2F61),
    ];
    for error in permanent {
        assert!(is_permanent_failure(&error), "{error:?}");
    }
    let transient = [
        DecodeError::busy(),
        DecodeError::memory_admission(),
        DecodeError::Canceled,
        DecodeError::OutOfMemory { message: message() },
        DecodeError::Io(io_error(std::io::ErrorKind::Other, "unreadable")),
        DecodeError::FileNotFound { message: message() },
        DecodeError::Other { message: message() },
        com(0x8007_0040), // the network name is no longer available
        com(0x8007_05AA), // no system resources
        DecodeError::not_supported_with_inner_hresult("x", 0x8007_05AF_u32 as i32),
    ];
    for error in transient {
        assert!(!is_permanent_failure(&error), "{error:?}");
    }
}
