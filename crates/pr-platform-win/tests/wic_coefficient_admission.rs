#![cfg(windows)]
//! SECURITY-REVIEW-2026-12-03 media-1 (Rust-only hardening): the WIC decoder admits the full-size coefficient buffers of
//! a progressive JPEG. The decode tests need real WIC; the memory is a double, the JPEG is synthetic.

use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pr_core::abstractions::{PhysicalSourceReader, ReadSeek, SourceReadPriority, SourceReader};
use pr_imaging::decode_types::DecodeRequest;
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::jpeg_coefficients::HEADER_SCAN_LIMIT;
use pr_imaging::memory_headroom::{MemoryInfo, MemoryInfoSource};
use pr_imaging::pixel_memory::PixelBufferImageCodec;
use pr_platform_win::wic::decoder::{WicDirectDecoder, ensure_coefficients_fit};

const GIB: i64 = 1 << 30;
const SIDE: u16 = 6000;
/// Decode box width of the scaled decodes: the output stays far below the 128 MiB guard threshold.
const BOX: i32 = 600;

fn memory(free: i64) -> Arc<dyn MemoryInfoSource> {
    Arc::new(move || MemoryInfo {
        total_available: 32 * GIB,
        load: 32 * GIB - free,
    })
}

fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, marker];
    out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// A flat grey 4:4:4 JPEG of `SIDE` x `SIDE` (216,000,000 coefficient bytes when progressive): progressive = one DC
/// scan of 1 bit per block, baseline = DC plus end-of-block, 2 bits per block.
fn flat_jpeg(progressive: bool) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    let mut table = vec![0];
    table.extend_from_slice(&[1; 64]);
    out.extend(segment(0xDB, &table));
    let [high, low] = SIDE.to_be_bytes();
    let sof = if progressive { 0xC2 } else { 0xC0 };
    out.extend(segment(
        sof,
        &[8, high, low, high, low, 3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0],
    ));
    // One Huffman code of length 1 for the symbol 0, as DC table and (baseline) AC table.
    for class in [0x00, 0x10] {
        let mut huffman = vec![class, 1];
        huffman.extend_from_slice(&[0; 16]);
        out.extend(segment(0xC4, &huffman));
    }
    let last = if progressive { 0 } else { 63 };
    out.extend(segment(0xDA, &[3, 1, 0, 2, 0, 3, 0, 0, last, 0]));
    let blocks = usize::from(SIDE.div_ceil(8)).pow(2) * 3;
    let bits = blocks * if progressive { 1 } else { 2 };
    out.resize(out.len() + bits / 8, 0);
    if bits % 8 != 0 {
        out.push((1 << (8 - bits % 8)) - 1);
    }
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

fn decoder(source_reader: Arc<dyn SourceReader>, free: i64) -> WicDirectDecoder {
    WicDirectDecoder::new(
        Arc::new(PixelBufferImageCodec::INSTANCE),
        Some(source_reader),
        memory(free),
    )
}

#[test]
fn ensure_coefficients_fit_refuses_only_a_multi_scan_file_without_room() {
    let none = memory(0);
    assert!(ensure_coefficients_fit(600, 600, 1_440_000, 0, none.as_ref()).is_ok());
    let error = ensure_coefficients_fit(600, 600, 1_440_000, 216_000_000, none.as_ref()).unwrap_err();
    assert!(matches!(error.kind(), DecodeError::MemoryAdmission { .. }), "{error:?}");
    // A 100 MP progressive 4:4:4 original on a machine with 8 GiB free.
    assert!(ensure_coefficients_fit(12_000, 8_400, 403_200_000, 604_800_000, memory(8 * GIB).as_ref()).is_ok());
}

#[test]
#[ignore = "native: needs WIC"]
fn decode_progressive_without_room_for_its_coefficients_is_a_memory_admission() {
    let bytes: Arc<[u8]> = flat_jpeg(true).into();
    let refused = decoder(Arc::new(PhysicalSourceReader), 100_000_000)
        .decode(&DecodeRequest::new("p.jpg", BOX).with_bytes(Arc::clone(&bytes)));
    let error = refused.err().expect("refused");
    assert!(matches!(error.kind(), DecodeError::MemoryAdmission { .. }), "{error:?}");
    let view = decoder(Arc::new(PhysicalSourceReader), 8 * GIB)
        .decode(&DecodeRequest::new("p.jpg", BOX).with_bytes(bytes))
        .expect("decodes with free memory");
    assert_eq!(view.original_width(), i32::from(SIDE));
}

#[test]
#[ignore = "native: needs WIC"]
fn decode_baseline_of_the_same_size_ignores_the_coefficient_admission() {
    let bytes: Arc<[u8]> = flat_jpeg(false).into();
    decoder(Arc::new(PhysicalSourceReader), 100_000_000)
        .decode(&DecodeRequest::new("b.jpg", BOX).with_bytes(bytes))
        .expect("a baseline JPEG decodes as before");
}

struct CountingSource {
    inner: Cursor<Vec<u8>>,
    read: Arc<AtomicUsize>,
}

impl Read for CountingSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buf)?;
        self.read.fetch_add(count, Ordering::SeqCst);
        Ok(count)
    }
}

impl Seek for CountingSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

struct CountingReader {
    data: Vec<u8>,
    read: Arc<AtomicUsize>,
}

impl SourceReader for CountingReader {
    fn open_source(&self, _: &std::path::Path, _: SourceReadPriority, _: usize) -> io::Result<Box<dyn ReadSeek>> {
        Ok(Box::new(CountingSource {
            inner: Cursor::new(self.data.clone()),
            read: Arc::clone(&self.read),
        }))
    }
}

// The path source: the header walk goes through the read window, so a file below the window is still read once.
#[test]
#[ignore = "native: needs WIC"]
fn decode_from_a_source_reader_refuses_progressive_and_reads_the_file_once() {
    let data = flat_jpeg(true);
    assert!(data.len() < 1024 * 1024);
    for (free, accepted) in [(100_000_000, false), (8 * GIB, true)] {
        let read = Arc::new(AtomicUsize::new(0));
        let reader = Arc::new(CountingReader {
            data: data.clone(),
            read: Arc::clone(&read),
        });
        let result = decoder(reader, free).decode(&DecodeRequest::new("p.jpg", BOX));
        assert_eq!(result.is_ok(), accepted);
        if let Err(error) = result {
            assert!(matches!(error.kind(), DecodeError::MemoryAdmission { .. }), "{error:?}");
        }
        assert!(
            read.load(Ordering::SeqCst) <= data.len(),
            "{}",
            read.load(Ordering::SeqCst)
        );
    }
}

/// `jpeg` with more than the source walk's limit of valid COM segments right after `SOI`.
fn pad_past_the_walk_limit(jpeg: &[u8]) -> Vec<u8> {
    let comment = segment(0xFE, &[0; 65_533]);
    let count = usize::try_from(HEADER_SCAN_LIMIT).expect("fits") / comment.len() + 1;
    let mut out = jpeg[..2].to_vec();
    for _ in 0..count {
        out.extend_from_slice(&comment);
    }
    out.extend_from_slice(&jpeg[2..]);
    out
}

// Bytes in memory are walked to the end: padding hides neither a progressive frame nor a baseline one.
#[test]
#[ignore = "native: needs WIC"]
fn decode_from_bytes_sees_the_frame_behind_padding_segments() {
    for (progressive, accepted) in [(true, false), (false, true)] {
        let bytes: Arc<[u8]> = pad_past_the_walk_limit(&flat_jpeg(progressive)).into();
        let result = decoder(Arc::new(PhysicalSourceReader), 100_000_000)
            .decode(&DecodeRequest::new("p.jpg", BOX).with_bytes(bytes));
        assert_eq!(result.is_ok(), accepted, "progressive: {progressive}");
        if let Err(error) = result {
            assert!(matches!(error.kind(), DecodeError::MemoryAdmission { .. }), "{error:?}");
        }
    }
}

// A source walk that reaches its limit assumes progressive 4:4:4: refused only when that would not fit. The baseline
// file shows that the assumption, not the real frame, decides.
#[test]
#[ignore = "native: needs WIC"]
fn decode_from_a_source_reader_past_the_walk_limit_assumes_the_worst_case() {
    for progressive in [true, false] {
        let data = pad_past_the_walk_limit(&flat_jpeg(progressive));
        for (free, accepted) in [(100_000_000, false), (8 * GIB, true)] {
            let reader = Arc::new(CountingReader {
                data: data.clone(),
                read: Arc::default(),
            });
            let result = decoder(reader, free).decode(&DecodeRequest::new("p.jpg", BOX));
            match result {
                Ok(_) => assert!(accepted, "progressive: {progressive}"),
                Err(error) => {
                    assert!(!accepted, "progressive: {progressive}: {error:?}");
                    assert!(matches!(error.kind(), DecodeError::MemoryAdmission { .. }), "{error:?}");
                }
            }
        }
    }
}
