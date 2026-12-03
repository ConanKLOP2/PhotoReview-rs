//! SECURITY-REVIEW-2026-12-03 media-1 (Rust-only hardening): the shared JPEG header walk and coefficient admission.

use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicUsize, Ordering};

use pr_imaging::jpeg_coefficients::{
    HEADER_SCAN_LIMIT, coefficient_buffer_bytes, coefficients_have_headroom, read_frame_layout,
};
use pr_imaging::memory_headroom::{MemoryInfo, MemoryInfoSource};

const MIB: i64 = 1 << 20;
const GIB: i64 = 1 << 30;

/// 800x800 4:4:4 progressive: 3 x 100 x 100 blocks of 128 bytes.
const EXPECTED: i64 = 3_840_000;

fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, marker];
    out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn frame_and_scan() -> Vec<u8> {
    let mut out = segment(0xC2, &[8, 3, 32, 3, 32, 3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0]);
    out.extend(segment(0xDA, &[3, 1, 0, 2, 0, 3, 0, 0, 0, 0]));
    out
}

fn jpeg(before_frame: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    out.extend_from_slice(before_frame);
    out.extend(frame_and_scan());
    out
}

#[test]
fn walk_skips_what_libjpeg_skips_before_the_frame() {
    for prefix in [
        &[][..],
        &[0x12, 0x34][..],
        &[0xFF, 0x00][..],
        &[0xFF, 0xFF, 0xFF][..],
        &[0xFF, 0xD0][..],
        &[0xFF, 0xE5, 0x00, 0x00][..],
    ] {
        assert_eq!(
            coefficient_buffer_bytes(&jpeg(prefix), 800, 800),
            EXPECTED,
            "{prefix:?}"
        );
    }
}

#[test]
fn walk_of_a_non_jpeg_or_a_header_without_frame_is_none() {
    assert!(read_frame_layout(Cursor::new(&b"\x89PNG\r\n"[..])).is_none());
    assert!(read_frame_layout(Cursor::new(&[0xFF, 0xD8, 0xFF, 0xD9][..])).is_none());
    assert!(read_frame_layout(Cursor::new(&[][..])).is_none());
}

#[test]
fn walk_gives_up_beyond_the_scan_limit() {
    let mut bytes = vec![0xFF, 0xD8];
    bytes.resize(HEADER_SCAN_LIMIT as usize, 0);
    bytes.extend(frame_and_scan());
    assert!(read_frame_layout(Cursor::new(bytes)).is_none());
}

/// Counts the bytes the walk takes from its source.
struct Counting<'a> {
    inner: Cursor<Vec<u8>>,
    read: &'a AtomicUsize,
}

impl Read for Counting<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buf)?;
        self.read.fetch_add(count, Ordering::SeqCst);
        Ok(count)
    }
}

impl Seek for Counting<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

#[test]
fn walk_reads_only_the_headers_and_seeks_over_large_segments() {
    let mut prefix = Vec::new();
    for _ in 0..4 {
        prefix.extend(segment(0xE1, &vec![0; 60_000]));
    }
    let mut bytes = jpeg(&prefix);
    bytes.resize(bytes.len() + 4_000_000, 0x55);
    let read = AtomicUsize::new(0);
    let layout = read_frame_layout(Counting {
        inner: Cursor::new(bytes),
        read: &read,
    })
    .expect("a frame");
    assert_eq!(layout.coefficient_bytes(800, 800), EXPECTED);
    assert!(
        read.load(Ordering::SeqCst) <= 6 * 4096,
        "{}",
        read.load(Ordering::SeqCst)
    );
}

struct Memory {
    total: i64,
    load: i64,
    reads: AtomicUsize,
}

impl MemoryInfoSource for Memory {
    fn read(&self) -> MemoryInfo {
        self.reads.fetch_add(1, Ordering::SeqCst);
        MemoryInfo {
            total_available: self.total,
            load: self.load,
        }
    }
}

fn memory(free: i64) -> Memory {
    Memory {
        total: 32 * GIB,
        load: 32 * GIB - free,
        reads: AtomicUsize::new(0),
    }
}

#[test]
fn admission_below_the_threshold_never_reads_memory() {
    let source = memory(0);
    assert!(coefficients_have_headroom(28 * MIB, 100 * MIB - 1, &source));
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);
    assert!(!coefficients_have_headroom(28 * MIB, 100 * MIB, &source));
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
}

#[test]
fn admission_peak_is_coefficients_plus_twice_the_output() {
    assert!(coefficients_have_headroom(400 * MIB, 600 * MIB, &memory(1400 * MIB)));
    assert!(!coefficients_have_headroom(
        400 * MIB,
        600 * MIB,
        &memory(1400 * MIB - 1)
    ));
    assert!(!coefficients_have_headroom(i64::MAX, i64::MAX, &memory(GIB)));
}
