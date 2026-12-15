//! Exhaustive proofs for `wic/decoder.rs` branches no input can tell apart, each run over the whole divergence domain; no WIC, no window station.
//! `ensure_output_fits` `buffer_length < 0` (0 never reaches it); `FlipHorizontal.0 | Rotate270.0` and `| Rotate90.0` (disjoint constants, so `|` equals `^`);
//! `orientation > 1` (differs only at 1, where the transform is `Rotate0`; the all-`i32` version is `mut3_wic_decoder_proofs`, run with `MUT3_EXHAUSTIVE=1`).

use pr_imaging::memory_headroom::{GUARD_THRESHOLD_BYTES, MemoryInfo};
use pr_platform_win::wic::decoder::{ensure_output_fits, map_to_transform_options};
use windows::Win32::Graphics::Imaging::{
    WICBitmapTransformFlipHorizontal, WICBitmapTransformOptions, WICBitmapTransformRotate0, WICBitmapTransformRotate90,
    WICBitmapTransformRotate270,
};

#[test]
fn a_zero_byte_buffer_is_admitted_before_the_negative_check_and_without_reading_memory() {
    const { assert!(GUARD_THRESHOLD_BYTES > 0, "0 lies inside 0..GUARD_THRESHOLD_BYTES") };
    let must_not_be_read =
        || -> MemoryInfo { panic!("memory must not be read for a buffer below the guard threshold") };
    for (width, height) in [(0, 0), (0, 5), (5, 0), (0, i32::MAX), (i32::MAX, 0)] {
        ensure_output_fits(width, height, 0, &must_not_be_read).expect("a zero byte buffer is admitted");
    }
    // The negative side of the same condition still fails without reading memory.
    assert!(ensure_output_fits(1, 1, -1, &must_not_be_read).is_err());
}

#[test]
fn the_combined_flip_and_rotate_flags_have_disjoint_bits() {
    let flip = WICBitmapTransformFlipHorizontal.0;
    for (orientation, rotate) in [(5, WICBitmapTransformRotate270.0), (7, WICBitmapTransformRotate90.0)] {
        assert_eq!(flip & rotate, 0, "flip and rotate share no bit, so `|` equals `^`");
        assert_eq!(
            map_to_transform_options(orientation),
            WICBitmapTransformOptions(flip + rotate),
            "orientation {orientation}"
        );
        assert_eq!(flip | rotate, flip ^ rotate);
    }
}

#[test]
fn orientation_one_maps_to_rotate_zero_so_the_rotator_branch_is_a_no_op() {
    assert_eq!(map_to_transform_options(1), WICBitmapTransformRotate0);
}
