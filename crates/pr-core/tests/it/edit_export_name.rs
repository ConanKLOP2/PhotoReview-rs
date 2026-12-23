//! Tests for `pr_core::edit::export_name` (Rust-only, docs/LIGHTROOM-PLAN.md E6).

use std::path::{Path, PathBuf};

use pr_core::edit::export_name::{export_file_name, export_folder};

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
        export_file_name(Path::new(r"C:\p\a.b.NEF"), 1).as_deref(),
        Some("a.b.jpg")
    );
}

#[test]
fn later_attempts_add_the_number_from_two() {
    let source = Path::new(r"C:\p\a.jpg");
    assert_eq!(export_file_name(source, 2).as_deref(), Some("a (2).jpg"));
    assert_eq!(export_file_name(source, 10).as_deref(), Some("a (10).jpg"));
    assert_eq!(export_file_name(source, 0), None);
}

#[test]
fn long_stem_is_cut_so_the_name_fits_255_utf16_units() {
    let source = PathBuf::from(format!(r"C:\p\{}.cr3", "a".repeat(300)));
    let first = export_file_name(&source, 1).expect("name");
    let tenth = export_file_name(&source, 10).expect("name");
    assert_eq!(first, format!("{}.jpg", "a".repeat(251)));
    assert_eq!(tenth, format!("{} (10).jpg", "a".repeat(246)));
}

#[test]
fn long_stem_never_splits_a_surrogate_pair() {
    // 200 two-unit characters: 400 units; only 125 whole ones (250 units) fit before ".jpg".
    let source = PathBuf::from(format!(r"C:\p\{}.jpg", "\u{1F600}".repeat(200)));
    let name = export_file_name(&source, 1).expect("name");
    assert_eq!(name, format!("{}.jpg", "\u{1F600}".repeat(125)));
}
