//! Tests for `pr_core::edit::export_name` (Rust-only, docs/LIGHTROOM-PLAN.md E6).

use std::path::{Path, PathBuf};

use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_name::{
    MAX_PATTERN, MergeKind, export_file_name, export_folder, export_stem_file_name, export_version_file_name,
    is_name_pattern, merged_file_name, merged_folder, pattern_stem, with_sequence,
};

#[test]
fn export_folder_is_export_beside_the_photo() {
    assert_eq!(
        export_folder(Path::new(r"C:\photos\trip\a.jpg")),
        Some(PathBuf::from(r"C:\photos\trip\Export"))
    );
}

#[test]
fn export_folder_without_parent_or_file_name_is_none() {
    assert_eq!(export_folder(Path::new("a.jpg")), None);
    assert_eq!(export_folder(Path::new(r"C:\")), None);
    assert_eq!(export_folder(Path::new("")), None);
}

#[test]
fn file_name_replaces_the_extension_and_keeps_inner_dots() {
    assert_eq!(
        export_file_name(Path::new(r"C:\p\a.b.NEF"), "jpg", 1).as_deref(),
        Some("a.b.jpg")
    );
}

#[test]
fn later_attempts_add_the_number_from_two() {
    let source = Path::new(r"C:\p\a.jpg");
    assert_eq!(export_file_name(source, "jpg", 2).as_deref(), Some("a (2).jpg"));
    assert_eq!(export_file_name(source, "jpg", 10).as_deref(), Some("a (10).jpg"));
    assert_eq!(export_file_name(source, "jpg", 0), None);
}

#[test]
fn long_stem_is_cut_so_the_name_fits_255_utf16_units() {
    let source = PathBuf::from(format!(r"C:\p\{}.cr3", "a".repeat(300)));
    let first = export_file_name(&source, "jpg", 1).expect("name");
    let tenth = export_file_name(&source, "jpg", 10).expect("name");
    assert_eq!(first, format!("{}.jpg", "a".repeat(251)));
    assert_eq!(tenth, format!("{} (10).jpg", "a".repeat(246)));
}

#[test]
fn long_stem_never_splits_a_surrogate_pair() {
    // 200 two-unit characters: 400 units; only 125 whole ones (250 units) fit before ".jpg".
    let source = PathBuf::from(format!(r"C:\p\{}.jpg", "\u{1F600}".repeat(200)));
    let name = export_file_name(&source, "jpg", 1).expect("name");
    assert_eq!(name, format!("{}.jpg", "\u{1F600}".repeat(125)));
}

#[test]
fn merged_folder_is_merged_beside_the_reference() {
    assert_eq!(
        merged_folder(Path::new(r"C:\photos\trip\a.jpg")),
        Some(PathBuf::from(r"C:\photos\trip\Merged"))
    );
    assert_eq!(merged_folder(Path::new("a.jpg")), None);
    assert_eq!(merged_folder(Path::new(r"C:\")), None);
}

#[test]
fn merged_names_carry_the_kind_and_are_numbered_from_two() {
    let source = Path::new(r"C:\p\a.b.NEF");
    let blend = |attempt| merged_file_name(source, MergeKind::Blend, attempt);
    assert_eq!(blend(0), None);
    assert_eq!(blend(1).as_deref(), Some("a.b-blend.jpg"));
    assert_eq!(blend(2).as_deref(), Some("a.b-blend (2).jpg"));
    assert_eq!(
        merged_file_name(source, MergeKind::Panorama, 1).as_deref(),
        Some("a.b-pano.jpg")
    );
    let hdr = |attempt| merged_file_name(source, MergeKind::Hdr, attempt);
    assert_eq!(hdr(1).as_deref(), Some("a.b-hdr.dng"));
    assert_eq!(hdr(2).as_deref(), Some("a.b-hdr (2).dng"));
}

#[test]
fn long_merged_stem_is_cut_and_keeps_the_tag() {
    let source = PathBuf::from(format!(r"C:\p\{}.cr3", "a".repeat(300)));
    let first = merged_file_name(&source, MergeKind::Blend, 1).expect("name");
    let tenth = merged_file_name(&source, MergeKind::Blend, 10).expect("name");
    assert_eq!(first, format!("{}-blend.jpg", "a".repeat(245)));
    assert_eq!(tenth, format!("{}-blend (10).jpg", "a".repeat(240)));
}

#[test]
fn a_version_is_named_by_its_id_and_numbered_like_an_export() {
    let source = Path::new(r"C:\p\a.cr3");
    assert_eq!(
        export_version_file_name(source, 2, "jpg", 1).as_deref(),
        Some("a v2.jpg")
    );
    assert_eq!(
        export_version_file_name(source, 2, "jpg", 2).as_deref(),
        Some("a v2 (2).jpg")
    );
    assert_eq!(
        export_version_file_name(source, 17, "jpg", 3).as_deref(),
        Some("a v17 (3).jpg")
    );
    assert_eq!(export_version_file_name(source, 2, "jpg", 0), None);
    let long = PathBuf::from(format!(r"C:\p\{}.cr3", "a".repeat(300)));
    let name = export_version_file_name(&long, 2, "jpg", 1).expect("name");
    assert_eq!(name, format!("{} v2.jpg", "a".repeat(248)));
}

#[test]
fn another_extension_takes_the_place_of_jpg() {
    let source = Path::new(r"C:\p\a.cr3");
    assert_eq!(export_file_name(source, "tif", 1).as_deref(), Some("a.tif"));
    assert_eq!(export_file_name(source, "tif", 2).as_deref(), Some("a (2).tif"));
    assert_eq!(
        export_version_file_name(source, 3, "tif", 2).as_deref(),
        Some("a v3 (2).tif")
    );
}

#[test]
fn a_long_stem_is_cut_for_the_extension_it_gets() {
    let source = PathBuf::from(format!(r"C:\p\{}.cr3", "a".repeat(300)));
    let tiff = export_file_name(&source, "tif", 1).expect("name");
    assert_eq!(tiff, format!("{}.tif", "a".repeat(251)));
    let long = export_file_name(&source, "tiff", 10).expect("name");
    assert_eq!(long, format!("{} (10).tiff", "a".repeat(245)));
}

#[test]
fn every_format_has_a_key_that_parses_back_and_an_extension() {
    let listed: Vec<(&str, &str, bool)> = ExportFormat::ALL
        .iter()
        .map(|format| (format.key(), format.extension(), format.sixteen()))
        .collect();
    assert_eq!(
        listed,
        [
            ("jpeg", "jpg", false),
            ("png8", "png", false),
            ("png16", "png", true),
            ("tiff8", "tif", false),
            ("tiff16", "tif", true),
            ("dng", "dng", false),
            ("jpeghdr", "jpg", false)
        ]
    );
    for format in ExportFormat::ALL {
        let dng = format == ExportFormat::Dng;
        assert_eq!(format.takes_size(), !dng);
        assert_eq!(format.takes_mark(), !dng);
        assert_eq!(
            format.uses_quality(),
            matches!(format, ExportFormat::Jpeg | ExportFormat::JpegHdr)
        );
    }
    for format in ExportFormat::ALL {
        assert_eq!(ExportFormat::parse(format.key()), Some(format));
    }
    assert_eq!(ExportFormat::parse("png"), None);
    assert_eq!(ExportFormat::default(), ExportFormat::Jpeg);
}

#[test]
fn a_name_pattern_takes_its_tokens_from_the_photo() {
    let source = Path::new(r"C:\p\IMG_1.a.NEF");
    for (pattern, date, expected) in [
        ("{name}", None, "IMG_1.a"),
        ("{date}_{n}_{name}", Some("2026-03-05"), "2026-03-05_001_IMG_1.a"),
        ("{date} trip", None, "no-date trip"),
        ("Trip. . ", None, "Trip"),
        ("CON", None, "_CON"),
        ("lpt1.{n}", None, "_lpt1.001"),
    ] {
        assert_eq!(
            pattern_stem(source, pattern, 1, date).as_deref(),
            Some(expected),
            "{pattern}"
        );
    }
    // Braces in the photo's own name are not tokens.
    let braced = pattern_stem(Path::new(r"C:\p\{n}.jpg"), "{name}", 1, None);
    assert_eq!(braced.as_deref(), Some("{n}"));
}

#[test]
fn a_pattern_that_cannot_name_a_windows_file_is_refused() {
    let long = "x".repeat(MAX_PATTERN + 1);
    for pattern in [
        "",
        "   ",
        "...",
        "a/b",
        r"a\b",
        "a:b",
        "a*",
        "a?",
        "a\"",
        "a<",
        "a|",
        "a\tb",
        "{nom}",
        "{name",
        "a}",
        r"..\{name}",
        long.as_str(),
    ] {
        assert!(!is_name_pattern(pattern), "{pattern:?}");
        assert_eq!(
            pattern_stem(Path::new(r"C:\p\a.jpg"), pattern, 1, None),
            None,
            "{pattern:?}"
        );
    }
    assert!(is_name_pattern(&"x".repeat(MAX_PATTERN)));
}

#[test]
fn a_pattern_of_the_longest_length_still_names_the_photo_after_999() {
    let pattern = format!("{}{{n}}", "x".repeat(MAX_PATTERN - 3));
    assert!(is_name_pattern(&pattern));

    let stem = pattern_stem(Path::new(r"C:\p\a.jpg"), &pattern, 1000, None);

    assert_eq!(stem, Some(format!("{}1000", "x".repeat(MAX_PATTERN - 3))));
}

#[test]
fn the_sequence_has_at_least_three_digits() {
    assert_eq!(with_sequence("{n}-{n}", 7), "007-007");
    assert_eq!(with_sequence("{n}", 1234), "1234");
}

#[test]
fn a_patterned_name_is_numbered_like_any_other_and_fits_a_segment() {
    let name = |version, attempt| export_stem_file_name("a", version, "jpg", attempt);
    assert_eq!(name(None, 1).as_deref(), Some("a.jpg"));
    assert_eq!(name(None, 2).as_deref(), Some("a (2).jpg"));
    assert_eq!(name(Some(3), 2).as_deref(), Some("a v3 (2).jpg"));
    assert_eq!(name(None, 0), None);
    let long = export_stem_file_name(&"y".repeat(400), None, "jpg", 1).expect("name");
    assert_eq!(long.len(), 255);
}
