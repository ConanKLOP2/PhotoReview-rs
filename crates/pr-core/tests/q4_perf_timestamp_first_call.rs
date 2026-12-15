//! The FIRST `timestamp()` call of a process: this binary holds exactly one test, so the base `Instant` is created by this very call.
//! The first value is `elapsed_ticks + 1`; the mutants (`- 1` / `* 1`) give 0 or negative whenever the call measures under 1 us. It never fails on correct code.

use pr_core::diagnostics::perf::timestamp;

// C#: PhotoReviewPerf.Ms / Stopwatch.GetTimestamp callers use 0 as "not started"; the Rust port promises "+1: never 0".
#[test]
fn the_first_timestamp_of_a_process_is_never_zero_or_negative() {
    let first = timestamp();
    assert!(first >= 1, "first timestamp {first}");
    assert!(timestamp() >= first);
}
