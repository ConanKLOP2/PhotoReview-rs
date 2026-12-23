//! Allocation counts of the `pr_core` listing hot paths, which the value tests cannot see.
//!
//! A binary of its own because of the counting global allocator, and in this crate because `pr-core` may not gain
//! `unsafe` (P-64). The count is per thread, so allocations of the test harness threads are not seen.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;

use pr_core::catalog::natural_cmp::build_natural_key;
use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::types::CatalogEntry;
use pr_core::model::RawPairMode;

thread_local! {
    /// Blocks this thread has asked the allocator for (`const`: reading it never allocates).
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

fn count_one() {
    // `try_with`: the allocator also runs while a thread is torn down.
    let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
}

struct CountingAllocator;

// SAFETY: every method forwards to `System` unchanged (same layout, same pointer); only a thread-local is touched.
unsafe impl GlobalAlloc for CountingAllocator {
    // SAFETY: same contract as `System.alloc`.
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count_one();
        // SAFETY: the caller's `GlobalAlloc::alloc` contract is passed through to `System` untouched.
        unsafe { System.alloc(layout) }
    }

    // SAFETY: same contract as `System.alloc_zeroed`.
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count_one();
        // SAFETY: the caller's `GlobalAlloc::alloc_zeroed` contract is passed through to `System` untouched.
        unsafe { System.alloc_zeroed(layout) }
    }

    // SAFETY: same contract as `System.dealloc`.
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` and `layout` are exactly what the caller got from this allocator.
        unsafe { System.dealloc(ptr, layout) }
    }

    // SAFETY: same contract as `System.realloc`.
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count_one();
        // SAFETY: the caller's `GlobalAlloc::realloc` contract is passed through to `System` untouched.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Runs `work` and returns how many blocks it asked for (`realloc` included), with its result still alive.
fn allocations<T>(work: impl FnOnce() -> T) -> (usize, T) {
    let before = ALLOCATIONS.with(Cell::get);
    let result = black_box(work());
    (ALLOCATIONS.with(Cell::get) - before, result)
}

#[test]
fn natural_key_of_a_camera_name_is_one_allocation() {
    let (count, key) = allocations(|| build_natural_key(black_box("IMG_0012.jpg")));

    assert_eq!(key, "img_000000000212\0.jpg");
    assert_eq!(count, 1);
}

#[test]
fn shared_snapshot_is_one_allocation() {
    let entries: Vec<CatalogEntry> = ["C:\\p\\a.jpg", "C:\\p\\b.jpg", "C:\\p\\c.jpg"]
        .into_iter()
        .map(|path| CatalogEntry::new(path).expect("a non-blank path"))
        .collect();
    let mut catalog = ReviewCatalog::new();
    catalog.reset(entries, RawPairMode::Separate, None);

    let (count, snapshot) = allocations(|| black_box(&catalog).shared_snapshot());

    assert_eq!(snapshot.len(), 3);
    assert_eq!(count, 1);
}
