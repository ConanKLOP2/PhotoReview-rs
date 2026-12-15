//! Exhaustive proofs for equivalent-looking branches of `wic/decoder.rs`, run over the whole domain in which they could differ.
//! `decoder.rs:232:38` `apply_orientation && orientation > 1`: with `orientation <= 1` the transform is `Rotate0` (checked over every `i32` outside 2..=8);
//! with `apply_orientation == false` the orientation is read without a single query, so it is 1.

use pr_platform_win::wic::decoder::map_to_transform_options;
use pr_platform_win::wic::exif_reader::read_metadata_values;
use windows::Win32::Graphics::Imaging::WICBitmapTransformRotate0;

#[test]
fn every_i32_outside_two_to_eight_maps_to_rotate_zero() {
    // Takes about two minutes in a debug build: runs only when MUT3_EXHAUSTIVE is set (the evidence run sets it).
    if std::env::var_os("MUT3_EXHAUSTIVE").is_none() {
        return;
    }
    let rotate0 = WICBitmapTransformRotate0;
    let mut checked = 0_u64;
    let mut orientation = i32::MIN;
    loop {
        if !(2..=8).contains(&orientation) {
            assert_eq!(
                map_to_transform_options(std::hint::black_box(orientation)),
                rotate0,
                "orientation {orientation}"
            );
            checked += 1;
        }
        if orientation == i32::MAX {
            break;
        }
        orientation += 1;
    }
    assert_eq!(checked, (1_u64 << 32) - 7);
}

#[test]
fn the_values_two_to_eight_are_the_only_rotations() {
    let rotate0 = WICBitmapTransformRotate0;
    for orientation in 2..=8 {
        assert_ne!(
            map_to_transform_options(orientation),
            rotate0,
            "orientation {orientation}"
        );
    }
}

#[test]
fn without_apply_orientation_the_orientation_is_one_and_no_tag_is_queried() {
    let mut calls = 0_u32;
    let read = read_metadata_values(
        |_name| {
            calls += 1;
            // A query that would answer if it were asked.
            Ok(None)
        },
        false,
        None,
    );
    assert_eq!(read.orientation, 1);
    assert_eq!(calls, 0, "no query for the orientation half");
    let read = read_metadata_values(|_| panic!("nothing may be queried"), false, None);
    assert_eq!(read.orientation, 1);
    assert!(read.exif.is_none());
}

// `decoder.rs:654:15` `pixels > i64::MAX / 4` vs `>=`: differ only at `width * height == 2^61 - 1`, a Mersenne prime with no `i32` factorisation;
// the check runs over EVERY `i32` side (a side of 0 or a negative side cannot reach the constant).
#[test]
fn no_pair_of_i32_sides_multiplies_to_i64_max_over_four() {
    if std::env::var_os("MUT3_EXHAUSTIVE").is_none() {
        return;
    }
    let boundary: i64 = i64::MAX / 4;
    assert_eq!(boundary, (1_i64 << 61) - 1);
    for width in 1..=i64::from(i32::MAX) {
        let width = std::hint::black_box(width);
        if boundary % width == 0 {
            let height = boundary / width;
            assert!(
                height > i64::from(i32::MAX),
                "width {width} would pair with height {height}"
            );
        }
    }
    // Negative and zero sides cannot reach a positive product; the function maps both of them to a non-saturating value.
    assert_eq!(pr_platform_win::wic::decoder::output_byte_length(0, i32::MAX), 0);
    assert_eq!(
        pr_platform_win::wic::decoder::output_byte_length(-1, i32::MAX),
        -4 * i64::from(i32::MAX)
    );
    // Saturation happens for large products and never for small ones.
    assert_eq!(
        pr_platform_win::wic::decoder::output_byte_length(i32::MAX, i32::MAX),
        i64::MAX
    );
    assert_eq!(
        pr_platform_win::wic::decoder::output_byte_length(1, i32::MAX),
        4 * i64::from(i32::MAX)
    );
}
