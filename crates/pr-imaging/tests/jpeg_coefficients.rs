//! SECURITY-REVIEW-2026-12-03 media-1 (Rust-only hardening): the shared JPEG header walk and coefficient admission.

use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicUsize, Ordering};

use pr_imaging::jpeg_coefficients::{
    HEADER_SCAN_LIMIT, HeaderScan, coefficient_buffer_bytes, coefficients_have_headroom, scan_jpeg_slice,
    scan_jpeg_source,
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
fn walk_of_a_non_jpeg_or_a_header_without_frame_is_no_frame() {
    for bytes in [&b"\x89PNG\r\n"[..], &[0xFF, 0xD8, 0xFF, 0xD9][..], &[][..]] {
        assert_eq!(scan_jpeg_slice(bytes), HeaderScan::NoFrame, "{bytes:?}");
        assert_eq!(scan_jpeg_source(Cursor::new(bytes)), HeaderScan::NoFrame, "{bytes:?}");
    }
}

/// Bytes of a largest possible COM segment: marker, length and 65533 payload bytes.
const COM_SEGMENT: usize = 65_537;
/// COM segments that together exceed [`HEADER_SCAN_LIMIT`].
const COM_SEGMENTS_PAST_LIMIT: usize = HEADER_SCAN_LIMIT as usize / COM_SEGMENT + 1;

/// `SOI`, valid COM segments of exactly `length` bytes in total, then `rest`.
fn padded(length: usize, rest: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    let mut left = length;
    while left > 0 {
        // Never leave a remainder too short for a segment of its own.
        let size = if left <= COM_SEGMENT {
            left
        } else {
            COM_SEGMENT.min(left - 4)
        };
        out.extend(segment(0xFE, &vec![0; size - 4]));
        left -= size;
    }
    assert_eq!(out.len(), 2 + length);
    out.extend_from_slice(rest);
    out
}

/// A baseline 800x800 frame with `components` 4:4:4 components.
fn baseline_frame(components: u8) -> Vec<u8> {
    let mut payload = vec![8, 3, 32, 3, 32, components];
    for id in 1..=components {
        payload.extend_from_slice(&[id, 0x11, 0]);
    }
    segment(0xC0, &payload)
}

fn scan_header(components: u8) -> Vec<u8> {
    let mut payload = vec![components];
    for id in 1..=components {
        payload.extend_from_slice(&[id, 0]);
    }
    payload.extend_from_slice(&[0, 63, 0]);
    segment(0xDA, &payload)
}

#[test]
fn slice_walk_has_no_limit_behind_padding_segments() {
    let padding = COM_SEGMENTS_PAST_LIMIT * COM_SEGMENT;
    let progressive = padded(padding, &frame_and_scan());
    assert!(matches!(scan_jpeg_slice(&progressive), HeaderScan::Frame(_)));
    assert_eq!(coefficient_buffer_bytes(&progressive, 800, 800), EXPECTED);
    let mut baseline = baseline_frame(3);
    baseline.extend(scan_header(3));
    assert_eq!(coefficient_buffer_bytes(&padded(padding, &baseline), 800, 800), 0);
}

#[test]
fn source_walk_at_the_limit_assumes_progressive_444() {
    // Baseline behind the padding: the walk cannot know that, so it assumes the worst.
    let mut baseline = baseline_frame(3);
    baseline.extend(scan_header(3));
    let scan = scan_jpeg_source(Cursor::new(padded(COM_SEGMENTS_PAST_LIMIT * COM_SEGMENT, &baseline)));
    assert!(matches!(scan, HeaderScan::LimitReached(_)), "{scan:?}");
    assert_eq!(scan.coefficient_bytes(800, 800), EXPECTED);
}

#[test]
fn source_walk_that_ends_just_within_the_limit_sees_the_real_headers() {
    let mut headers = baseline_frame(3);
    headers.extend(scan_header(3));
    // The walk passes SOI, the padding, the frame segment, and the scan marker, length and component count.
    let walked = 2 + baseline_frame(3).len() + 5;
    let padding = HEADER_SCAN_LIMIT as usize - walked;
    let within = scan_jpeg_source(Cursor::new(padded(padding, &headers)));
    assert!(matches!(within, HeaderScan::Frame(_)), "{within:?}");
    assert_eq!(within.coefficient_bytes(800, 800), 0);
    // One byte more and the component count of the scan is unknown: not "single scan".
    let beyond = scan_jpeg_source(Cursor::new(padded(padding + 1, &headers)));
    assert!(matches!(beyond, HeaderScan::LimitReached(_)), "{beyond:?}");
    assert_eq!(beyond.coefficient_bytes(800, 800), EXPECTED);
}

#[test]
fn source_walk_at_the_limit_keeps_the_components_of_a_frame_it_saw() {
    // A four-component sequential frame within the limit, its scan header beyond it.
    let mut bytes = padded(0, &baseline_frame(4));
    bytes.extend_from_slice(&padded(COM_SEGMENTS_PAST_LIMIT * COM_SEGMENT, &scan_header(4))[2..]);
    let scan = scan_jpeg_source(Cursor::new(bytes));
    assert!(matches!(scan, HeaderScan::LimitReached(_)), "{scan:?}");
    assert_eq!(scan.coefficient_bytes(800, 800), EXPECTED / 3 * 4);
}

#[test]
fn source_walk_whose_limit_falls_inside_the_frame_header_assumes_the_worst() {
    // The limit is reached in the middle of the frame header payload.
    let bytes = padded(HEADER_SCAN_LIMIT as usize - 8, &baseline_frame(3));
    let scan = scan_jpeg_source(Cursor::new(bytes));
    assert!(matches!(scan, HeaderScan::LimitReached(_)), "{scan:?}");
    assert_eq!(scan.coefficient_bytes(800, 800), EXPECTED);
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
    let scan = scan_jpeg_source(Counting {
        inner: Cursor::new(bytes),
        read: &read,
    });
    assert!(matches!(scan, HeaderScan::Frame(_)), "{scan:?}");
    assert_eq!(scan.coefficient_bytes(800, 800), EXPECTED);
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

#[test]
fn header_scan_limit_is_64_mib() {
    assert_eq!(HEADER_SCAN_LIMIT, 67_108_864);
}

/// SOI, a frame header with marker `sof` and one `(h << 4) | v` byte per component, and a scan header of `scan` components.
fn sampled(sof: u8, width: u16, height: u16, factors: &[u8], scan: u8) -> Vec<u8> {
    let mut payload = vec![8];
    payload.extend_from_slice(&height.to_be_bytes());
    payload.extend_from_slice(&width.to_be_bytes());
    payload.push(factors.len() as u8);
    for (index, &factor) in factors.iter().enumerate() {
        payload.extend_from_slice(&[index as u8 + 1, factor, 0]);
    }
    let mut out = vec![0xFF, 0xD8];
    out.extend(segment(sof, &payload));
    out.extend(scan_header(scan));
    out
}

// Expected values are counted by hand: blocks per axis = ceil(ceil(size * factor / max) / 8), padded to a multiple of the
// factor; 128 bytes per block, summed over the components.
#[test]
fn subsampled_components_are_counted_at_their_own_size_padded_to_whole_mcus() {
    for (factors, width, height, blocks) in [
        // 4:2:0: Y 3x3 padded to 4x4, each chroma 2x2.
        (&[0x22, 0x11, 0x11][..], 17, 17, 16 + 4 + 4),
        // 4:2:2: Y 5x2 padded to 6x2, each chroma 3x2.
        (&[0x21, 0x11, 0x11][..], 33, 9, 12 + 6 + 6),
        // 4:4:0: the same turned by 90 degrees.
        (&[0x12, 0x11, 0x11][..], 9, 33, 12 + 6 + 6),
        // 4:1:1: Y 5x1 padded to 8x1, each chroma 2x1.
        (&[0x41, 0x11, 0x11][..], 40, 8, 8 + 2 + 2),
    ] {
        let bytes = sampled(0xC2, width, height, factors, 3);
        assert_eq!(
            coefficient_buffer_bytes(&bytes, i32::from(width), i32::from(height)),
            blocks * 128,
            "{factors:02X?} {width}x{height}"
        );
    }
}

#[test]
fn sequential_frame_is_counted_only_when_its_first_scan_lacks_components() {
    for sof in [0xC0, 0xC1] {
        let full = |scan| coefficient_buffer_bytes(&sampled(sof, 800, 800, &[0x11; 3], scan), 800, 800);
        assert_eq!(full(1), EXPECTED, "{sof:02X}");
        assert_eq!(full(2), EXPECTED, "{sof:02X}");
        assert_eq!(full(3), 0, "{sof:02X}");
    }
}

#[test]
fn data_with_one_wrong_start_of_image_byte_is_not_a_jpeg() {
    let valid = jpeg(&[]);
    assert!(matches!(scan_jpeg_slice(&valid), HeaderScan::Frame(_)));
    for index in [0, 1] {
        let mut wrong = valid.clone();
        wrong[index] = 0x00;
        assert_eq!(scan_jpeg_slice(&wrong), HeaderScan::NoFrame, "byte {index}");
    }
}
