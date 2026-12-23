//! Which sidecar a rating goes to (R5a) over the in-memory disk. Rust-only, no C# counterpart.

use std::path::PathBuf;
use std::sync::Arc;

use pr_core::metadata::{SidecarTarget, TargetRefusal, metadata_key, sidecar_target};
use pr_test_support::{FakeFileSystem, HookFileSystem};

const DIR: &str = r"C:\photos";

fn path(name: &str) -> String {
    format!(r"{DIR}\{name}")
}

fn disk(files: &[&str]) -> FakeFileSystem {
    let disk = FakeFileSystem::new();
    for file in files {
        disk.add_file(path(file), b"x");
    }
    disk
}

fn target(files: &[&str], photo: &str) -> Result<SidecarTarget, TargetRefusal> {
    sidecar_target(&disk(files), &path(photo)).unwrap()
}

fn into(image: &str, sidecar: &str) -> Result<SidecarTarget, TargetRefusal> {
    Ok(SidecarTarget {
        image: PathBuf::from(path(image)),
        sidecar: PathBuf::from(path(sidecar)),
    })
}

#[test]
fn a_proprietary_raw_owns_base_xmp() {
    for raw in ["a.cr2", "a.CR3", "a.nef", "a.arw", "a.raf", "a.orf", "a.rw2"] {
        assert_eq!(target(&[raw], raw), into(raw, "a.xmp"), "{raw}");
    }
}

#[test]
fn a_jpeg_with_a_same_name_raw_writes_the_raws_sidecar() {
    assert_eq!(target(&["a.jpg", "a.cr3"], "a.jpg"), into("a.cr3", "a.xmp"));
    assert_eq!(target(&["A.JPEG", "a.CR2"], "A.JPEG"), into("a.CR2", "A.xmp"));
    // A RAW the app cannot open owns the sidecar just the same.
    assert_eq!(target(&["a.jpg", "a.pef"], "a.jpg"), into("a.pef", "a.xmp"));
    // A proprietary RAW beside a DNG is the owner.
    assert_eq!(target(&["a.jpg", "a.dng", "a.nef"], "a.jpg"), into("a.nef", "a.xmp"));
}

#[test]
fn a_lone_jpeg_is_refused() {
    assert_eq!(
        target(&["a.jpg", "b.cr3", "a.png"], "a.jpg"),
        Err(TargetRefusal::LoneJpeg)
    );
    // `a.cr3.jpg` does not have the base name `a`.
    assert_eq!(target(&["a.jpg", "a.jpg.cr3"], "a.jpg"), Err(TargetRefusal::LoneJpeg));
}

#[test]
fn read_only_formats_are_refused_even_beside_a_raw() {
    for name in [
        "a.dng", "a.tif", "a.tiff", "a.png", "a.heic", "a.webp", "a.bmp", "a.gif",
    ] {
        assert_eq!(
            target(&[name, "a.cr3"], name),
            Err(TargetRefusal::ReadOnlyFormat),
            "{name}"
        );
    }
    assert_eq!(target(&["a.jpg", "a.dng"], "a.jpg"), Err(TargetRefusal::ReadOnlyFormat));
}

#[test]
fn a_base_name_that_is_an_image_keeps_its_sidecar_for_that_image() {
    assert_eq!(
        target(&["a.jpg.cr3", "a.jpg"], "a.jpg.cr3"),
        Err(TargetRefusal::SidecarOfAnotherImage)
    );
    // Without that image the name is free.
    assert_eq!(target(&["a.jpg.cr3"], "a.jpg.cr3"), into("a.jpg.cr3", "a.jpg.xmp"));
}

#[test]
fn a_folder_that_cannot_be_listed_is_an_error_not_a_lone_jpeg() {
    let hooked = HookFileSystem::new(Arc::new(disk(&["a.jpg", "a.cr3"])));
    hooked.set_enumerate_files_hook(Some(Arc::new(|_: &std::path::Path| {
        Some(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
    })));
    assert!(sidecar_target(&hooked, &path("a.jpg")).is_err());
}

#[test]
fn a_jpeg_and_its_raw_share_one_value_key_and_nothing_else_does() {
    assert_eq!(metadata_key(&path("A.jpg")), metadata_key(&path("a.CR3")));
    assert_eq!(metadata_key(&path("a.jpeg")), metadata_key(&path("a.nef")));
    for other in ["a.png", "a.dng", "a.tif"] {
        assert_ne!(metadata_key(&path(other)), metadata_key(&path("a.cr3")), "{other}");
    }
    assert_ne!(metadata_key(&path("a.cr3")), metadata_key(&path("b.cr3")));
}
