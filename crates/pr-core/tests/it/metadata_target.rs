//! Which sidecar a rating goes to (R5a) over the in-memory disk. Rust-only, no C# counterpart.

use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;

use pr_core::io::physical::PhysicalFileSystem;
use pr_core::metadata::{
    Label, LabelNames, MetadataTarget, Rating, SidecarTarget, TargetRefusal, XmpMetadata, metadata_key,
    metadata_target, read_jpeg_xmp, read_photo_sidecar, read_photo_xmp, sidecar_target,
};
use pr_test_support::{FakeFileSystem, FsOp, HookFileSystem, TempRoot};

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

// Rust-only (L4): the values a JPEG, its RAW and a lone JPEG show are read through the same target rules.
#[test]
fn read_photo_xmp_reads_the_owning_sidecar_and_nothing_for_the_rest() {
    let root = TempRoot::new("read-photo-xmp");
    let sidecar = concat!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">"#,
        r#"<rdf:Description xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4" xmp:Label="Red"/>"#,
        "</rdf:RDF></x:xmpmeta>"
    );
    for (name, bytes) in [
        ("a.cr2", ""),
        ("a.jpg", ""),
        ("a.xmp", sidecar),
        ("lone.jpg", ""),
        ("b.cr2", ""),
    ] {
        std::fs::write(root.join(name), bytes).expect("write");
    }
    std::fs::write(root.join("b.xmp"), "not xml").expect("write");
    let values = |name: &str| {
        let photo = root.join(name);
        read_photo_xmp(
            &PhysicalFileSystem,
            photo.to_str().expect("utf-8"),
            &LabelNames::default(),
        )
        .expect("read")
    };
    for name in ["a.cr2", "a.jpg"] {
        let read = values(name);
        assert_eq!((read.rating, read.label), (Rating::new(4), Some(Label::Red)), "{name}");
    }
    assert_eq!(values("lone.jpg"), XmpMetadata::default());
    assert_eq!(values("b.cr2"), XmpMetadata::default());
}

// Rust-only: the read path opens the sidecar before it asks which photo owns it (ADR-D-2026-12-24).
#[test]
fn a_photo_without_a_sidecar_is_answered_by_one_open() {
    for (files, photo) in [
        (&["a.jpg", "a.cr3"][..], "a.jpg"),
        (&["a.cr3"][..], "a.cr3"),
        (&["a.jpg"][..], "a.jpg"),
    ] {
        let disk = disk(files);
        assert_eq!(read_photo_sidecar(&disk, &path(photo)).unwrap(), None, "{files:?}");
        assert_eq!(disk.count(FsOp::OpenRead), 1, "{files:?}");
        assert_eq!(disk.count(FsOp::EnumerateFiles), 0, "{files:?}");
    }
}

#[test]
fn a_sidecar_is_opened_once_and_read_for_the_raw_and_its_jpeg() {
    for (photo, listings) in [("a.jpg", 1), ("a.cr3", 0)] {
        let disk = disk(&["a.jpg", "a.cr3", "a.xmp"]);
        assert_eq!(
            read_photo_sidecar(&disk, &path(photo)).unwrap(),
            Some(b"x".to_vec()),
            "{photo}"
        );
        assert_eq!(disk.count(FsOp::OpenRead), 1, "{photo}");
        assert_eq!(disk.count(FsOp::EnumerateFiles), listings, "{photo}");
    }
}

#[test]
fn a_refused_photo_shows_nothing_beside_a_sidecar() {
    for (files, photo) in [
        (&["a.jpg", "a.xmp"][..], "a.jpg"),
        (&["a.jpg", "a.dng", "a.xmp"][..], "a.jpg"),
        (&["a.jpg.cr3", "a.jpg", "a.jpg.xmp"][..], "a.jpg.cr3"),
    ] {
        assert_eq!(
            read_photo_sidecar(&disk(files), &path(photo)).unwrap(),
            None,
            "{files:?}"
        );
    }
}

#[test]
fn a_read_only_format_opens_nothing() {
    for photo in ["a.dng", "a.png"] {
        let disk = disk(&[photo, "a.xmp"]);
        assert_eq!(read_photo_sidecar(&disk, &path(photo)).unwrap(), None, "{photo}");
        assert_eq!(disk.count(FsOp::OpenRead), 0, "{photo}");
    }
}

#[test]
fn a_sidecar_that_cannot_be_opened_is_an_error_only_for_a_photo_that_owns_it() {
    let owned = disk(&["a.cr3", "a.xmp"]);
    owned.fail(FsOp::OpenRead, path("a.xmp"), ErrorKind::PermissionDenied);
    assert!(read_photo_sidecar(&owned, &path("a.cr3")).is_err());

    let lone = disk(&["a.jpg", "a.xmp"]);
    lone.fail(FsOp::OpenRead, path("a.xmp"), ErrorKind::PermissionDenied);
    assert_eq!(read_photo_sidecar(&lone, &path("a.jpg")).unwrap(), None);
}

#[test]
fn a_failed_first_open_is_tried_again() {
    let disk = disk(&["a.cr3", "a.xmp"]);
    disk.fail_times(FsOp::OpenRead, path("a.xmp"), ErrorKind::PermissionDenied, 1);
    assert_eq!(read_photo_sidecar(&disk, &path("a.cr3")).unwrap(), Some(b"x".to_vec()));
}

#[test]
fn an_unlisted_folder_matters_only_when_there_is_a_sidecar() {
    let unlisted = |files: &[&str]| {
        let hooked = HookFileSystem::new(Arc::new(disk(files)));
        hooked.set_enumerate_files_hook(Some(Arc::new(|_: &std::path::Path| {
            Some(std::io::Error::from(ErrorKind::PermissionDenied))
        })));
        read_photo_sidecar(&hooked, &path("a.jpg"))
    };
    assert_eq!(unlisted(&["a.jpg", "a.cr3"]).unwrap(), None);
    assert!(unlisted(&["a.jpg", "a.cr3", "a.xmp"]).is_err());
}

#[test]
fn a_photo_path_without_a_folder_is_still_an_error() {
    let error = read_photo_sidecar(&disk(&[]), "a.cr3").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
}

fn embedded(files: &[&str], photo: &str) -> Result<MetadataTarget, TargetRefusal> {
    metadata_target(&disk(files), &path(photo), true).unwrap()
}

#[test]
fn without_embedding_the_metadata_target_is_the_sidecar_target() {
    for (files, photo) in [
        (&["a.cr3"][..], "a.cr3"),
        (&["a.jpg", "a.cr3"][..], "a.jpg"),
        (&["a.jpg"][..], "a.jpg"),
        (&["a.jpg", "a.dng"][..], "a.jpg"),
        (&["a.jpg.cr3", "a.jpg"][..], "a.jpg.cr3"),
        (&["a.png"][..], "a.png"),
    ] {
        assert_eq!(
            metadata_target(&disk(files), &path(photo), false).unwrap(),
            target(files, photo).map(MetadataTarget::Sidecar),
            "{files:?}"
        );
    }
}

#[test]
fn with_embedding_a_jpeg_is_written_itself_and_beside_its_raw_both() {
    let itself = || Ok(MetadataTarget::Embedded(PathBuf::from(path("a.jpg"))));
    assert_eq!(embedded(&["a.jpg"], "a.jpg"), itself());
    assert_eq!(embedded(&["a.jpg", "a.dng"], "a.jpg"), itself());
    assert_eq!(
        embedded(&["a.jpg", "a.cr3"], "a.jpg"),
        Ok(MetadataTarget::Both {
            image: PathBuf::from(path("a.jpg")),
            sidecar: into("a.cr3", "a.xmp").unwrap(),
        })
    );
    assert_eq!(
        embedded(&["a.cr3"], "a.cr3"),
        into("a.cr3", "a.xmp").map(MetadataTarget::Sidecar)
    );
    assert_eq!(embedded(&["a.png"], "a.png"), Err(TargetRefusal::ReadOnlyFormat));

    let hooked = HookFileSystem::new(Arc::new(disk(&["a.jpg", "a.cr3"])));
    hooked.set_enumerate_files_hook(Some(Arc::new(|_: &std::path::Path| {
        Some(std::io::Error::from(ErrorKind::PermissionDenied))
    })));
    assert!(metadata_target(&hooked, &path("a.jpg"), true).is_err());
}

/// Start of image and one XMP segment, with nothing after it.
fn jpeg_head(packet: &str) -> Vec<u8> {
    let payload = [&b"http://ns.adobe.com/xap/1.0/\0"[..], packet.as_bytes()].concat();
    let length = u16::try_from(payload.len() + 2).unwrap().to_be_bytes();
    // An APP0 and fill bytes before it are passed over.
    [
        &[0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 1, 2, 0xFF, 0xFF, 0xE1][..],
        &length,
        &payload,
    ]
    .concat()
}

#[test]
fn read_jpeg_xmp_reads_the_head_of_the_file_only() {
    let packet = concat!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">"#,
        r#"<rdf:Description xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4" xmp:Label="Red"/>"#,
        "</rdf:RDF></x:xmpmeta>"
    );
    let disk = FakeFileSystem::new();
    let values = |name: &str, bytes: &[u8]| {
        disk.add_file(path(name), bytes);
        read_jpeg_xmp(&disk, &path(name), &LabelNames::default()).unwrap()
    };
    // The file ends right after the segment: nothing behind it is needed.
    let read = values("a.jpg", &jpeg_head(packet));
    assert_eq!((read.rating, read.label), (Rating::new(4), Some(Label::Red)));

    let whole = jpeg_head(packet);
    for (name, bytes) in [
        ("cut.jpg", &whole[..whole.len() - 1]),
        ("none.jpg", &[0xFF, 0xD8, 0xFF, 0xDA, 0, 2][..]),
        ("text.jpg", b"not a jpeg"),
        ("empty.jpg", b""),
        ("bad.jpg", &jpeg_head("not xml")[..]),
    ] {
        assert_eq!(values(name, bytes), XmpMetadata::default(), "{name}");
    }

    disk.reset_counts();
    assert_eq!(values("a.cr3", &whole), XmpMetadata::default());
    assert_eq!(disk.count(FsOp::OpenRead), 0);
    disk.fail(FsOp::OpenRead, path("a.jpg"), ErrorKind::PermissionDenied);
    assert!(read_jpeg_xmp(&disk, &path("a.jpg"), &LabelNames::default()).is_err());
}
