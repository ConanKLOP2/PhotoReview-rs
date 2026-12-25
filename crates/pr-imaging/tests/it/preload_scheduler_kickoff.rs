//! Port of `tests/PhotoReview.Imaging.Tests/PreloadKickOffCallerTests.cs` (C# baseline d92d6aae, 153 lines): with the
//! whole folder cached, a navigation's preload kick examines only the window on the caller's (UI) thread; the rest of the
//! folder is checked on the run thread.
//!
//! Test notes: "examined on the caller" is read from the fake's per-path key thread (`key_thread`), recorded by every
//! `get_current_cache_key(entry)` call; the window is examined once per path, so the count is exact.

use crate::common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use common::preload_fakes::*;
use pr_imaging::preload::target::PreloadTarget;
use pr_imaging::preload_order::{BACKWARD_LOOKAHEAD, FORWARD_LOOKAHEAD, PreloadWindow};

const IMAGE_COUNT: usize = 500;

/// Every image cached, so a pass examines the whole folder without decoding anything.
fn all_cached(
    fs: &std::sync::Arc<pr_test_support::FakeFileSystem>,
) -> (
    std::sync::Arc<FakeTarget>,
    std::sync::Arc<[pr_core::catalog::types::CatalogEntry]>,
) {
    let entries = entries(fs, IMAGE_COUNT, "q-r26-kick");
    let target = FakeTarget::new(fs);
    for entry in entries.iter() {
        target.mark_cached(entry.path());
    }
    (target, entries)
}

/// Number of examined paths whose key was built on `caller`.
fn examined_on(
    target: &FakeTarget,
    entries: &[pr_core::catalog::types::CatalogEntry],
    caller: thread::ThreadId,
) -> usize {
    entries
        .iter()
        .filter(|e| target.key_thread(e.path()) == Some(caller))
        .count()
}

#[test]
fn whole_folder_cached_caller_thread_examines_only_the_window() {
    // C#: PreloadKickOffCallerTests.WholeFolderCached_CallerThreadExaminesOnlyTheWindow
    let fs = fake_fs();
    let (target, entries) = all_cached(&fs);
    let scheduler = create(
        &target,
        &entries,
        Setup::new(4, PreloadWindow::DEFAULT).full_folder_threshold(1 << 40),
    );

    let caller = thread::current().id();
    let lifetime = scheduler.preload_around(IMAGE_COUNT as i32 / 2);
    let on_caller = examined_on(&target, &entries, caller);
    assert!(finished(&lifetime));

    // The window plus the center image (the decode box is read from its key).
    let window = (FORWARD_LOOKAHEAD + BACKWARD_LOOKAHEAD + 1) as usize;
    assert!((1..=window).contains(&on_caller), "examined on the caller: {on_caller}");
    let examined = entries.iter().filter(|e| target.key_thread(e.path()).is_some()).count();
    assert_eq!(
        IMAGE_COUNT, examined,
        "the far images are still checked, off the caller"
    );
}

#[test]
fn whole_folder_cached_configured_window_caller_thread_examines_only_that_window() {
    // C#: PreloadKickOffCallerTests.WholeFolderCached_ConfiguredWindow_CallerThreadExaminesOnlyThatWindow
    // The caller-thread cap must follow the configured window too, not the hard-coded default constants.
    let fs = fake_fs();
    let (target, entries) = all_cached(&fs);
    let window = PreloadWindow::new(3, 1);
    let scheduler = create(&target, &entries, Setup::new(4, window).full_folder_threshold(1 << 40));

    let caller = thread::current().id();
    let lifetime = scheduler.preload_around(IMAGE_COUNT as i32 / 2);
    let on_caller = examined_on(&target, &entries, caller);
    assert!(finished(&lifetime));

    assert!(
        (1..=window.image_count() as usize).contains(&on_caller),
        "examined on the caller: {on_caller}"
    );
    let examined = entries.iter().filter(|e| target.key_thread(e.path()).is_some()).count();
    assert_eq!(
        IMAGE_COUNT, examined,
        "the far images are still checked, off the caller"
    );
}

#[test]
fn configured_window_preloads_exactly_forward_plus_backward_neighbours() {
    // C#: PreloadKickOffCallerTests.ConfiguredWindow_PreloadsExactlyForwardPlusBackwardNeighbours
    // A configured window of (3,1) preloads exactly the 3 forward + 1 backward neighbours of centre 25.
    let fs = fake_fs();
    let entries = entries(&fs, 50, "preload-window-test");
    let target = FakeTarget::new(&fs);
    let scheduler = create(
        &target,
        &entries,
        Setup::new(4, PreloadWindow::new(3, 1)).full_folder_threshold(0),
    );

    assert!(finished(&scheduler.preload_around(25)));

    let cached: Vec<usize> = (0..entries.len())
        .filter(|&i| target.is_cached(entries[i].path()))
        .collect();
    assert_eq!(4, target.cache_count());
    assert_eq!(vec![24, 26, 27, 28], cached);
}

// ---- "save CPU and RAM" (Rust-only) ----------------------------------------------------------------------------------

/// The entry indices of every started decode, ascending.
fn started_indices(target: &FakeTarget, entries: &[pr_core::catalog::types::CatalogEntry]) -> Vec<usize> {
    let started = target.started();
    let mut indices: Vec<usize> = started
        .iter()
        .filter_map(|path| entries.iter().position(|entry| entry.path() == path))
        .collect();
    indices.sort_unstable();
    assert_eq!(indices.len(), started.len());
    indices
}

/// The low-resource window around 20: two behind, eight ahead.
const LOW_WINDOW: [usize; 10] = [18, 19, 21, 22, 23, 24, 25, 26, 27, 28];

/// Every decode waits for the returned gate.
fn gate_decodes(target: &FakeTarget) -> Arc<Gate> {
    let gate = Arc::new(Gate::default());
    let held = Arc::clone(&gate);
    target.set_on_preload(move |_, cancel| {
        assert!(held.wait(Some(cancel)), "the gate opens");
        Ok(())
    });
    gate
}

#[test]
fn low_resource_off_loads_the_folder_and_on_only_the_window() {
    for on in [false, true] {
        let fs = fake_fs();
        let entries = entries(&fs, 40, "low-window");
        let target = FakeTarget::new(&fs);
        let scheduler = create(
            &target,
            &entries,
            Setup::new(4, PreloadWindow::DEFAULT).full_folder_threshold(1 << 40),
        );
        scheduler.set_low_resource(on);

        assert!(finished(&scheduler.preload_around(20)));

        let started = started_indices(&target, &entries);
        if on {
            assert_eq!(started, LOW_WINDOW);
        } else {
            assert_eq!(started.len(), 39);
        }
    }
}

#[test]
fn low_resource_runs_at_most_two_decodes_at_once() {
    let fs = fake_fs();
    let entries = entries(&fs, 40, "low-workers");
    let target = FakeTarget::new(&fs);
    let gate = Arc::new(Gate::default());
    let running = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    {
        let (held, running, most) = (Arc::clone(&gate), Arc::clone(&running), Arc::clone(&most));
        target.set_on_preload(move |_, cancel| {
            most.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            assert!(held.wait(Some(cancel)), "the gate opens");
            running.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        });
    }
    let scheduler = create(
        &target,
        &entries,
        Setup::new(8, PreloadWindow::DEFAULT).full_folder_threshold(1 << 40),
    );
    let dispatched = Arc::new(AtomicUsize::new(0));
    {
        let dispatched = Arc::clone(&dispatched);
        scheduler.set_dispatched_for_tests(Some(Arc::new(move |_: &str| {
            dispatched.fetch_add(1, Ordering::SeqCst);
        })));
    }
    scheduler.set_low_resource(true);

    let run = scheduler.preload_around(20);
    assert!(target.wait_started_count(2));
    assert_eq!(dispatched.load(Ordering::SeqCst), 2);
    gate.open();
    assert!(finished(&run));

    assert_eq!(most.load(Ordering::SeqCst), 2);
    assert_eq!(started_indices(&target, &entries), LOW_WINDOW);
}

#[test]
fn switching_low_resource_narrows_a_live_run_and_switching_back_fills_the_folder() {
    let fs = fake_fs();
    let entries = entries(&fs, 40, "low-live");
    let target = FakeTarget::new(&fs);
    let gate = gate_decodes(&target);
    let scheduler = create(
        &target,
        &entries,
        Setup::new(4, PreloadWindow::DEFAULT).full_folder_threshold(1 << 40),
    );

    let run = scheduler.preload_around(20);
    assert!(target.wait_started_count(4));
    scheduler.set_low_resource(true);
    gate.open();
    assert!(finished(&run));
    assert_eq!(started_indices(&target, &entries), LOW_WINDOW);

    scheduler.set_low_resource(false);
    assert!(finished(&scheduler.preload_around(20)));
    let everything: Vec<usize> = (0..40).filter(|&index| index != 20).collect();
    assert_eq!(started_indices(&target, &entries), everything);
}
