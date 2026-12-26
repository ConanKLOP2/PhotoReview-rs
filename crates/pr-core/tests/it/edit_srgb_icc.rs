//! Tests for `pr_core::edit::srgb_icc` (Rust-only).

use pr_core::edit::srgb_icc::srgb_icc;

fn u32_at(profile: &[u8], at: usize) -> usize {
    u32::from_be_bytes(profile[at..at + 4].try_into().expect("4 bytes")) as usize
}

/// The element of the tag `signature`.
fn tag<'a>(profile: &'a [u8], signature: &[u8; 4]) -> &'a [u8] {
    let entry = (0..u32_at(profile, 128))
        .map(|index| 132 + index * 12)
        .find(|&entry| &profile[entry..entry + 4] == signature)
        .expect("tag present");
    let (offset, size) = (u32_at(profile, entry + 4), u32_at(profile, entry + 8));
    &profile[offset..offset + size]
}

#[test]
fn the_header_names_a_version_2_rgb_display_profile_of_its_own_size() {
    let profile = srgb_icc();

    assert_eq!(u32_at(&profile, 0), profile.len());
    assert_eq!(profile.len(), 2500);
    assert_eq!(profile[8..12], [2, 0x10, 0, 0]);
    assert_eq!(&profile[12..24], b"mntrRGB XYZ ");
    assert_eq!(&profile[36..40], b"acsp");
    assert_eq!(
        [u32_at(&profile, 68), u32_at(&profile, 72), u32_at(&profile, 76)],
        [0xF6D6, 0x1_0000, 0xD32D]
    );
}

#[test]
fn every_tag_lies_aligned_inside_the_profile() {
    let profile = srgb_icc();
    let count = u32_at(&profile, 128);

    assert_eq!(count, 9);
    let table_end = 132 + count * 12;
    for entry in (0..count).map(|index| 132 + index * 12) {
        let (offset, size) = (u32_at(&profile, entry + 4), u32_at(&profile, entry + 8));
        assert_eq!(offset % 4, 0);
        assert!(offset >= table_end && offset + size <= profile.len(), "{offset} {size}");
    }
}

#[test]
fn the_three_channels_share_the_srgb_decoding_curve() {
    let profile = srgb_icc();
    let red = tag(&profile, b"rTRC");

    assert_eq!(red.as_ptr(), tag(&profile, b"gTRC").as_ptr());
    assert_eq!(red.as_ptr(), tag(&profile, b"bTRC").as_ptr());
    assert_eq!(&red[..4], b"curv");
    assert_eq!(u32_at(red, 8), 1024);
    assert_eq!(red.len(), 12 + 2048);
    let level = |index: usize| u16::from_be_bytes([red[12 + index * 2], red[13 + index * 2]]);
    assert_eq!((level(0), level(1), level(512), level(1023)), (0, 5, 14057, 65535));
}

#[test]
fn the_red_primary_is_the_one_adapted_to_d50() {
    let profile = srgb_icc();
    let red = tag(&profile, b"rXYZ");

    assert_eq!(&red[..4], b"XYZ ");
    assert_eq!([u32_at(red, 8), u32_at(red, 12), u32_at(red, 16)], [28580, 14582, 911]);
}
