//! SECURITY-REVIEW-2026-12-03 media-1 (Rust-only hardening): the memory admission of a progressive or multi-scan JPEG
//! counts libjpeg-turbo's full-size coefficient buffers, not only the DCT-scaled output. No `turbojpeg.dll`.

mod support;

use pr_imaging::decode_types::DecodeRequest;
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_turbojpeg::decoder::{coefficient_buffer_bytes, decode_fits};
use support::*;

const GIB: i64 = 1 << 30;

/// SOI, a frame header with the given marker, size and `(h, v)` sampling, and a scan header with `scan` components.
fn jpeg(sof: u8, width: u16, height: u16, sampling: &[(u8, u8)], scan: u8) -> Vec<u8> {
    let mut frame = vec![8];
    frame.extend_from_slice(&height.to_be_bytes());
    frame.extend_from_slice(&width.to_be_bytes());
    frame.push(sampling.len() as u8);
    for (index, &(h, v)) in sampling.iter().enumerate() {
        frame.extend_from_slice(&[index as u8 + 1, (h << 4) | v, 0]);
    }
    let mut out = vec![0xFF, 0xD8];
    out.extend(segment(sof, &frame));
    let mut sos = vec![scan];
    for index in 0..scan {
        sos.extend_from_slice(&[index + 1, 0]);
    }
    sos.extend_from_slice(&[0, 63, 0]);
    out.extend(segment(0xDA, &sos));
    out
}

const S444: [(u8, u8); 3] = [(1, 1), (1, 1), (1, 1)];
const S420: [(u8, u8); 3] = [(2, 2), (1, 1), (1, 1)];

#[test]
fn coefficient_bytes_progressive_counts_every_component_at_full_size() {
    let full = jpeg(0xC2, 12_000, 8_400, &S444, 3);
    assert_eq!(coefficient_buffer_bytes(&full, 12_000, 8_400), 604_800_000);
    let subsampled = jpeg(0xC2, 12_000, 8_400, &S420, 3);
    assert_eq!(coefficient_buffer_bytes(&subsampled, 12_000, 8_400), 302_400_000);
    // Rounding: Y 3x2 blocks padded to 4x2, each chroma 2x1 blocks.
    let small = jpeg(0xC2, 17, 9, &S420, 3);
    assert_eq!(coefficient_buffer_bytes(&small, 17, 9), (8 + 2 + 2) * 128);
}

#[test]
fn coefficient_bytes_single_scan_is_zero_and_sequential_multi_scan_is_counted() {
    for sof in [0xC0, 0xC1] {
        assert_eq!(coefficient_buffer_bytes(&jpeg(sof, 800, 800, &S444, 3), 800, 800), 0);
        assert_eq!(
            coefficient_buffer_bytes(&jpeg(sof, 800, 800, &S444, 1), 800, 800),
            3_840_000
        );
    }
    assert_eq!(coefficient_buffer_bytes(&[0xFF, 0xD8, 0xFF, 0xD9], 800, 800), 0);
}

#[test]
fn coefficient_bytes_a_short_length_segment_does_not_hide_the_frame() {
    let frame = jpeg(0xC2, 800, 800, &S444, 3);
    let mut hostile = vec![0xFF, 0xD8, 0xFF, 0xE5, 0x00, 0x00];
    hostile.extend_from_slice(&frame[2..]);
    assert_eq!(coefficient_buffer_bytes(&hostile, 800, 800), 3_840_000);
}

// More than 64 MiB of valid COM segments in front of the frame: the bytes are in memory, so the walk reaches it.
#[test]
fn coefficient_bytes_padding_segments_do_not_hide_the_frame() {
    let comment = segment(0xFE, &[0; 65_533]);
    let mut hostile = vec![0xFF, 0xD8];
    for _ in 0..1030 {
        hostile.extend_from_slice(&comment);
    }
    hostile.extend_from_slice(&jpeg(0xC2, 800, 800, &S444, 3)[2..]);
    assert!(hostile.len() > 64 << 20);
    assert_eq!(coefficient_buffer_bytes(&hostile, 800, 800), 3_840_000);
}

#[test]
fn coefficient_bytes_never_panics_on_truncated_headers() {
    let full = jpeg(0xC2, 800, 800, &S420, 3);
    for end in 0..full.len() {
        let _ = coefficient_buffer_bytes(&full[..end], 800, 800);
    }
}

#[test]
fn decode_fits_a_100_megapixel_progressive_photo_with_free_ram_passes() {
    let coefficients = coefficient_buffer_bytes(&jpeg(0xC2, 12_000, 8_400, &S444, 3), 12_000, 8_400);
    assert!(decode_fits(
        12_000 * 8_400 * 4,
        coefficients,
        memory(16 * GIB, 8 * GIB).as_ref()
    ));
    assert!(!decode_fits(
        12_000 * 8_400 * 4,
        coefficients,
        memory(16 * GIB, 15 * GIB).as_ref()
    ));
}

#[test]
fn decode_fits_small_progressive_and_small_single_scan_never_read_memory() {
    let source = memory(1, 1);
    assert!(decode_fits(1_000_000, 2_000_000, source.as_ref()));
    assert!(decode_fits(1_000_000, 0, source.as_ref()));
    assert_eq!(source.reads.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[test]
fn decode_huge_progressive_whose_scaled_output_fits_is_a_memory_admission() {
    // 65500x65500 4:2:0 at 1/8 needs about 268 MB of output but about 12.9 GB of coefficients.
    let source = memory(16 * GIB, 4 * GIB);
    let decoder = pure_decoder(
        factory_of(|| FakeDecompressor {
            width: 65_500,
            height: 65_500,
            decompress_error: Some(|| DecodeError::Other {
                message: "the native decode must not be reached".to_owned(),
            }),
            ..FakeDecompressor::default()
        }),
        source,
    );
    let bytes = jpeg(0xC2, 65_500, 65_500, &S420, 3);
    let Err(error) = decoder.decode(&DecodeRequest::new("p.jpg", 1920).with_bytes(bytes.into())) else {
        panic!("the decode must be refused");
    };
    assert!(matches!(error.kind(), DecodeError::MemoryAdmission { .. }), "{error:?}");
}
