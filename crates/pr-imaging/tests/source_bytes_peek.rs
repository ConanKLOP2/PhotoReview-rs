//! Rust-only: `SourceBytesCache::peek_file` (the metadata index takes cached bytes without reading). No C# twin.

use pr_imaging::cache::source_bytes::SourceBytesCache;
use pr_test_support::TempRoot;

#[test]
fn peek_file_returns_only_what_is_cached_for_the_file_as_it_is_now() {
    let root = TempRoot::new("source-bytes-peek");
    let photo = root.join("a.jpg");
    std::fs::write(&photo, b"abc").expect("write");
    let cache = SourceBytesCache::new(1 << 20, 0, None).expect("capacity");
    assert!(cache.peek_file(&photo).is_none());
    assert_eq!(cache.count(), 0, "a peek caches nothing");

    cache.get_or_read(&photo).expect("read");
    assert_eq!(cache.peek_file(&photo).as_deref(), Some(&b"abc"[..]));

    std::fs::write(&photo, b"changed").expect("write");
    assert!(cache.peek_file(&photo).is_none(), "another file now");
}
