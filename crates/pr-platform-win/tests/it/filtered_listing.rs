//! `filtered_listing::list_filtered` against a full listing, on the real file system inside a private `TempRoot`.

use std::fs::OpenOptions;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use pr_core::io::physical::{enumerate_files_with_lister, matches_win32_expression};
use pr_platform_win::filtered_listing::list_filtered;
use pr_test_support::TempRoot;

/// Creates `name` through the extended form, which keeps a trailing dot or space.
fn touch(dir: &Path, name: &str) {
    std::fs::write(format!(r"\\?\{}\{name}", dir.display()), b"x").unwrap();
}

fn full_listing(dir: &Path, pattern: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| !entry.file_type().unwrap().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| matches_win32_expression(pattern, name))
        .collect();
    names.sort();
    names
}

/// The filtered result, after checking that the OS filter answered and that it equals the full listing.
fn assert_parity(dir: &Path, pattern: &str) -> Vec<String> {
    let root = dir.to_str().unwrap();
    assert!(list_filtered(root, pattern).is_some(), "{pattern}: not handled");
    let mut names: Vec<String> = enumerate_files_with_lister(dir, pattern, Some(&list_filtered))
        .unwrap()
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, full_listing(dir, pattern), "{pattern}");
    names
}

#[test]
fn list_filtered_agrees_with_a_full_listing_on_awkward_names() {
    let root = TempRoot::new("filtered-names");
    let dir = root.path();
    for name in [
        "photo",
        "photo.xmp",
        "photo.jpg.xmp",
        "photo.a.b",
        "photo.",
        "photo ",
        "PHOTO.dng",
        "photo.ảnh",
        "photograph.xmp",
        "photo2.xmp",
        "xphoto.xmp",
        "trail .xmp",
        "trail..xmp",
        "trail.xmp",
        "Mixed.Case.JPG",
        "longfilename_a.xmp",
    ] {
        touch(dir, name);
    }
    std::fs::create_dir(dir.join("photo.folder")).unwrap();
    // FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM
    for (name, attributes) in [("photo.hidden", 0x2), ("photo.system", 0x4)] {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .attributes(attributes)
            .open(dir.join(name))
            .unwrap();
    }

    let photo = assert_parity(dir, "photo.*");
    for name in [
        "photo",
        "photo.",
        "photo.xmp",
        "PHOTO.dng",
        "photo.hidden",
        "photo.system",
    ] {
        assert!(photo.iter().any(|found| found == name), "{name} missing: {photo:?}");
    }
    assert!(
        !photo
            .iter()
            .any(|found| found == "photograph.xmp" || found == "photo.folder")
    );
    for pattern in [
        "PhOtO.*",
        "photo.jpg.*",
        "trail .*",
        "trail..*",
        "trail.*",
        "mixed.case.*",
        "longfilename_a.*",
        // The 8.3 alias of longfilename_a.xmp where the volume makes one: the OS matches it, the matcher does not.
        "LONGFI~1.*",
        "nothing.*",
    ] {
        assert_parity(dir, pattern);
    }
}

#[test]
fn list_filtered_returns_every_one_of_many_matches() {
    let root = TempRoot::new("filtered-many");
    for i in 0..300 {
        touch(root.path(), &format!("many.{i:03}"));
    }
    touch(root.path(), "other.xmp");

    assert_eq!(assert_parity(root.path(), "many.*").len(), 300);
}

#[test]
fn list_filtered_beyond_260_characters_agrees_with_a_full_listing() {
    let root = TempRoot::new("filtered-long");
    let dir = root
        .path()
        .join("a".repeat(100))
        .join("b".repeat(100))
        .join("c".repeat(100));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["deep.jpg", "deep.xmp", "deeper.xmp"] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }

    assert_eq!(assert_parity(&dir, "deep.*"), ["deep.jpg", "deep.xmp"]);
}

#[test]
fn list_filtered_leaves_a_missing_folder_to_the_full_listing() {
    let root = TempRoot::new("filtered-missing");
    let missing = root.join("nope");

    assert!(list_filtered(missing.to_str().unwrap(), "a.*").is_none());
    let error = enumerate_files_with_lister(&missing, "a.*", Some(&list_filtered)).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(3));
}

#[test]
fn list_filtered_declines_a_case_sensitive_folder() {
    let root = TempRoot::new("filtered-case");
    let dir = root.join("sensitive");
    std::fs::create_dir(&dir).unwrap();
    let enabled = std::process::Command::new("fsutil")
        .args(["file", "setCaseSensitiveInfo"])
        .arg(&dir)
        .arg("enable")
        .output()
        .is_ok_and(|output| output.status.success());
    // The flag needs a Windows feature that not every machine has; without it there is no such folder to decline.
    if !enabled {
        eprintln!("skipped: no case-sensitive folders on this machine");
        return;
    }
    std::fs::write(dir.join("IMG.xmp"), b"x").unwrap();

    assert!(list_filtered(dir.to_str().unwrap(), "img.*").is_none());
    let found = enumerate_files_with_lister(&dir, "img.*", Some(&list_filtered)).unwrap();
    assert_eq!(found, [dir.join("IMG.xmp")]);
}
