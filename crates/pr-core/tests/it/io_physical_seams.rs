//! Seams on `PhysicalFileSystem`.
//!
//! Disk tests work in a private `TempRoot`. The ones marked `#[ignore = "native: real disk"]` run with
//! `cargo test -p pr-core --test it -- io_physical_seams:: --ignored` on Windows.
#![cfg(windows)]

use std::cell::Cell;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;

use pr_core::abstractions::FileSystem;
use pr_core::io::physical::{
    FilteredEntries, PhysicalFileSystem, enumerate_files_with_lister, is_stat_missing, may_use_filtered_lister,
};
use pr_core::text::ordinal_upper;
use pr_test_support::TempRoot;

// The physical append stream IS the real file (C# `stream is FileStream fs`), so the
// PowerLossSafe journal can flush it to disk; flushing through it must persist what was written.
#[test]
#[ignore = "native: real disk"]
fn open_append_physical_stream_exposes_the_real_file() {
    let root = TempRoot::new("seam-append");
    let path = root.join("journal.jsonl");
    for durable in [false, true] {
        let mut stream = PhysicalFileSystem.open_append(&path, durable).unwrap();
        stream.write_all(b"line\r\n").unwrap();
        let file = stream.as_file_mut().expect("a physical append stream is a real file");
        file.sync_all().unwrap();
        assert_eq!(file.metadata().unwrap().len(), if durable { 12 } else { 6 });
    }
    assert_eq!(std::fs::read(&path).unwrap(), b"line\r\nline\r\n");
}

// which failed metadata queries mean "nothing there" (Ok(None)) and which mean "cannot be inspected" (Err).
#[test]
fn is_stat_missing_separates_absent_from_denied() {
    for code in [1, 2, 3, 6, 21, 53, 67, 87, 123, 161, 206, 267, 1231] {
        assert!(
            is_stat_missing(&io::Error::from_raw_os_error(code)),
            "raw {code} means nothing is there"
        );
    }
    for code in [5, 32, 33, 65, 1117] {
        assert!(
            !is_stat_missing(&io::Error::from_raw_os_error(code)),
            "raw {code} means the path cannot be inspected"
        );
    }
    assert!(is_stat_missing(&io::Error::from(io::ErrorKind::NotFound)));
    assert!(!is_stat_missing(&io::Error::from(io::ErrorKind::PermissionDenied)));
    assert!(!is_stat_missing(&io::Error::other("boom")));
}

// On the real disk, following the physical cases of golden `recovery-check` (C# PhysicalFileSystem.GetFileStat at
// d92d6aae): only blank and NUL paths throw there; every other odd name is "not there".
#[test]
#[ignore = "native: real disk"]
fn try_get_file_stat_physical_matches_the_recovery_check_goldens() {
    let root = TempRoot::new("seam-stat");
    let file = root.join("a.jpg");
    std::fs::write(&file, b"0123456789").unwrap();
    std::fs::create_dir_all(root.join("sub")).unwrap();
    let fs = PhysicalFileSystem;
    let dir = root.path().to_string_lossy().into_owned();

    let stat = fs.try_get_file_stat(&file).unwrap().expect("p-exists");
    assert_eq!(stat.length, 10);
    assert_eq!(Some(stat), fs.get_file_stat(&file), "same lookup as get_file_stat");
    // p-trailing-separator-source-exists: FileInfo trims ONE trailing separator.
    assert!(
        fs.try_get_file_stat(Path::new(&format!(r"{dir}\a.jpg\")))
            .unwrap()
            .is_some()
    );
    // p-extended-length-prefix-source
    assert!(
        fs.try_get_file_stat(Path::new(&format!(r"\\?\{dir}\a.jpg")))
            .unwrap()
            .is_some()
    );

    for (name, path) in [
        ("p-directory-at-source-path", format!(r"{dir}\sub")),
        ("p-missing", format!(r"{dir}\gone.jpg")),
        ("p-dest-folder-missing", format!(r"{dir}\gone\a.jpg")),
        ("p-file-as-folder", format!(r"{dir}\a.jpg\b.jpg")),
        ("p-wildcard-in-source", format!(r"{dir}\a*.jpg")),
        ("p-question-mark-in-source", format!(r"{dir}\a?.jpg")),
        ("p-less-than-in-source", format!(r"{dir}\a<b.jpg")),
        ("p-pipe-in-source", format!(r"{dir}\a|b.jpg")),
        ("p-colon-stream-in-source", format!(r"{dir}\a.jpg:s")),
        (
            "p-relative-source-missing",
            "pr-oracle-no-such-file-w307.jpg".to_owned(),
        ),
        ("p-component-300-chars", format!(r"{dir}\{}.jpg", "a".repeat(300))),
        ("p-reserved-device-name", format!(r"{dir}\CON")),
        (
            "p-unc-missing-server",
            r"\\pr-oracle-no-such-host-w307\s\a.jpg".to_owned(),
        ),
    ] {
        match fs.try_get_file_stat(Path::new(&path)) {
            Ok(None) => {}
            other => panic!("{name}: expected Ok(None), got {other:?}"),
        }
    }

    // p-path-40000-chars: Path.GetFullPath throws PathTooLongException (an IOException) for a resolved path longer than
    // the OS limit, so C# RecoveryFileCheck says Unreadable; here it is Err with ERROR_FILENAME_EXCED_RANGE (206).
    for (name, path) in [
        ("p-path-40000-chars", format!(r"{dir}\{}.jpg", "a".repeat(40000))),
        (
            "p-path-40000-chars-nested",
            format!(r"{dir}\{}", r"aaaaaaaaa\".repeat(4000)),
        ),
    ] {
        let err = fs.try_get_file_stat(Path::new(&path)).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(206), "{name}: {err:?}");
        assert_eq!(
            fs.get_file_stat(Path::new(&path)),
            None,
            "{name}: get_file_stat unchanged"
        );
    }

    for (name, path) in [
        ("p-empty-source", String::new()),
        ("p-whitespace-source", "  ".to_owned()),
        ("p-nul-in-source", format!("{dir}\\a\0b.jpg")),
    ] {
        let err = fs.try_get_file_stat(Path::new(&path)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{name}");
        assert_eq!(
            fs.get_file_stat(Path::new(&path)),
            None,
            "{name}: get_file_stat unchanged"
        );
    }
}

const ARCHIVE: u32 = 0x20;
const DIRECTORY: u32 = 0x10;

#[test]
fn may_use_filtered_lister_takes_only_an_ascii_literal_on_a_drive_path() {
    for pattern in ["base.*", "a.b.*", "base .*", "IMG_0001 (2).*"] {
        assert!(may_use_filtered_lister(r"C:\d", pattern), "{pattern}");
    }
    assert!(may_use_filtered_lister(r"C:\", "base.*"));
    for pattern in [
        "*", "*.*", ".*", "*.xmp", "base.xmp", "base.*x", "base*", "a*b.*", "a?.*", "a<.*", "a>.*", "a\".*", "a:b.*",
        "a|b.*", "a\u{1}.*", "bäse.*",
    ] {
        assert!(!may_use_filtered_lister(r"C:\d", pattern), "{pattern}");
    }
    for root in [r"\\server\share\d", r"\\?\C:\d", r"\\.\C:\d", "C:", "d", ""] {
        assert!(!may_use_filtered_lister(root, "base.*"), "{root}");
    }
}

/// Why an ASCII literal is enough: the matcher never equates a non-ASCII character with an ASCII one.
#[test]
fn ordinal_upper_never_maps_a_non_ascii_character_to_ascii() {
    let mapped: Vec<char> = ('\u{80}'..=char::MAX)
        .filter(|&c| ordinal_upper(c).is_ascii())
        .collect();
    assert!(mapped.is_empty(), "{mapped:?}");
}

#[test]
fn enumerate_files_with_lister_asks_the_lister_once_and_does_not_read_the_folder() {
    let root = TempRoot::new("seam-lister");
    std::fs::write(root.join("base.xmp"), b"x").unwrap();
    let calls = Cell::new(0);
    let fake = |folder: &str, pattern: &str| -> Option<FilteredEntries> {
        calls.set(calls.get() + 1);
        assert!(folder.ends_with("seam-lister"), "{folder}");
        assert_eq!(pattern, "base.*");
        Some(Ok(vec![(OsString::from("base.zzz"), ARCHIVE)]))
    };

    let found = enumerate_files_with_lister(root.path(), "base.*", Some(&fake)).unwrap();

    assert_eq!(found, [root.join("base.zzz")]);
    assert_eq!(calls.get(), 1);
}

#[test]
fn enumerate_files_with_lister_reads_the_folder_for_other_patterns() {
    let root = TempRoot::new("seam-lister-other");
    std::fs::write(root.join("base.xmp"), b"x").unwrap();
    let calls = Cell::new(0);
    let fake = |_: &str, _: &str| -> Option<FilteredEntries> {
        calls.set(calls.get() + 1);
        Some(Ok(Vec::new()))
    };

    for pattern in ["*", "*.xmp"] {
        let found = enumerate_files_with_lister(root.path(), pattern, Some(&fake)).unwrap();
        assert_eq!(found, [root.join("base.xmp")], "{pattern}");
    }
    assert!(
        enumerate_files_with_lister(root.path(), "bäse.*", Some(&fake))
            .unwrap()
            .is_empty()
    );
    assert_eq!(calls.get(), 0);
}

#[test]
fn enumerate_files_with_lister_filters_what_the_lister_over_matches() {
    let root = TempRoot::new("seam-lister-over");
    let fake = |_: &str, _: &str| -> Option<FilteredEntries> {
        Some(Ok([
            ("base", ARCHIVE),
            ("base.xmp", ARCHIVE),
            ("basement.xmp", ARCHIVE),
            ("other.jpg", ARCHIVE),
            ("base.dir", DIRECTORY),
            ("BASE.DNG", ARCHIVE),
        ]
        .into_iter()
        .map(|(name, attributes)| (OsString::from(name), attributes))
        .collect()))
    };

    let found = enumerate_files_with_lister(root.path(), "base.*", Some(&fake)).unwrap();

    assert_eq!(found, [root.join("base"), root.join("base.xmp"), root.join("BASE.DNG")]);
}

#[test]
fn enumerate_files_with_lister_returns_the_listers_error() {
    let root = TempRoot::new("seam-lister-error");
    std::fs::write(root.join("base.xmp"), b"x").unwrap();
    let fake = |_: &str, _: &str| -> Option<FilteredEntries> { Some(Err(io::Error::from_raw_os_error(5))) };

    let error = enumerate_files_with_lister(root.path(), "base.*", Some(&fake)).unwrap_err();

    assert_eq!(error.raw_os_error(), Some(5));
}

#[test]
fn enumerate_files_with_lister_reads_the_folder_when_the_lister_declines() {
    let root = TempRoot::new("seam-lister-none");
    std::fs::write(root.join("base.xmp"), b"x").unwrap();
    let fake = |_: &str, _: &str| -> Option<FilteredEntries> { None };

    let found = enumerate_files_with_lister(root.path(), "base.*", Some(&fake)).unwrap();

    assert_eq!(found, [root.join("base.xmp")]);
}

#[test]
fn enumerate_files_with_lister_checks_the_folder_before_the_lister() {
    let root = TempRoot::new("seam-lister-missing");
    let fake = |_: &str, _: &str| -> Option<FilteredEntries> { panic!("the lister was asked about a missing folder") };

    let error = enumerate_files_with_lister(&root.join("nope"), "base.*", Some(&fake)).unwrap_err();

    assert_eq!(error.raw_os_error(), Some(3));
}
