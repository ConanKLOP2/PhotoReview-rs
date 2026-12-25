//! `FolderSidecars` decides from the names of a folder what `read_photo_sidecar` decides from the disk. Rust-only, no
//! C# counterpart.

use std::path::PathBuf;

use pr_core::metadata::{FolderSidecars, read_photo_sidecar};
use pr_test_support::FakeFileSystem;

#[test]
fn sidecar_of_names_the_file_read_photo_sidecar_reads() {
    // (photo, the sidecar it shows)
    let cases: &[(&str, Option<&str>)] = &[
        ("a.jpg", Some("a.xmp")),
        ("a.cr2", Some("a.xmp")),
        // A lone JPEG shows none.
        ("b.jpg", None),
        // DNG is read-only, and its JPEG has no other RAW.
        ("c.dng", None),
        ("c.jpg", None),
        ("d.NEF", Some("D.XMP")),
        // `e.jpg.xmp` belongs to the image `e.jpg`.
        ("e.jpg.cr2", None),
        ("e.jpg", None),
        ("f.png", None),
        // A RAW the app cannot open owns the sidecar all the same.
        ("g.jpg", Some("g.xmp")),
        ("h.arw", None),
    ];
    let mut names: Vec<&str> = cases.iter().map(|(name, _)| *name).collect();
    names.extend([
        "a.xmp",
        "b.xmp",
        "c.xmp",
        "D.XMP",
        "e.jpg.xmp",
        "f.xmp",
        "g.crw",
        "g.xmp",
    ]);

    let folder = PathBuf::from(r"D:\P");
    let disk = FakeFileSystem::new();
    for name in &names {
        disk.add_file(folder.join(name), name.as_bytes());
    }
    let sidecars = FolderSidecars::new(names.iter().copied());

    for &(photo, expected) in cases {
        assert_eq!(sidecars.sidecar_of(photo), expected, "{photo} from the names");
        let path = folder.join(photo);
        let read = read_photo_sidecar(&disk, path.to_str().expect("path")).expect("read");
        assert_eq!(
            read,
            expected.map(|name| name.as_bytes().to_vec()),
            "{photo} from the disk"
        );
    }
}
