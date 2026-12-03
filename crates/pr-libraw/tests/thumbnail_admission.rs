//! SECURITY-REVIEW-2026-12-03 media-3 (Rust-only hardening): the embedded thumbnail passes a memory admission before
//! `unpack_thumb` allocates it. Fakes only (no `libraw.dll`).

mod support;

use pr_core::sync::CancelToken;
use pr_libraw::decoder::{NOT_ENOUGH_MEMORY_MESSAGE, THUMBNAIL_PEAK_BYTES, read_jpeg_thumbnail_admitted};
use support::*;

#[test]
fn read_jpeg_thumbnail_without_headroom_is_refused_before_unpack_thumb() {
    let log = Log::default();
    let api = FakeApi::arc(Script::default(), &log);
    let memory = memory_source(THUMBNAIL_PEAK_BYTES - 1, 0);
    let error = read_jpeg_thumbnail_admitted(&*api, "C:\\photos\\x.orf", &CancelToken::none(), memory.as_ref())
        .expect_error("no headroom");
    assert_eq!(kind_name(&error), "InvalidOperation");
    assert_eq!(error.message(), NOT_ENOUGH_MEMORY_MESSAGE);
    let lines = log.lines();
    assert!(!lines.iter().any(|line| line == "unpack_thumb"), "{lines:?}");
    assert!(lines.iter().any(|line| line == "libraw_close"), "{lines:?}");
}

#[test]
fn read_jpeg_thumbnail_with_exactly_the_peak_free_is_extracted() {
    let log = Log::default();
    let api = FakeApi::arc(Script::default(), &log);
    let memory = memory_source(THUMBNAIL_PEAK_BYTES, 0);
    let jpeg = read_jpeg_thumbnail_admitted(&*api, "C:\\photos\\x.orf", &CancelToken::none(), memory.as_ref())
        .expect("it fits");
    assert_eq!(jpeg, vec![0xFF, 0xD8, 0xFF, 0xD9]);
}
