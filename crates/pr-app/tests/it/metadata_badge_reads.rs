//! What a badge read costs, over the in-memory disk (ADR-D-2026-12-24-badge-sidecar-first). Rust-only, no C# counterpart.

use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::Arc;

use pr_app::coordinators::metadata::{MetadataWriter, SettingsMetadataWriter};
use pr_core::abstractions::{FileReplacer, SystemClock};
use pr_core::metadata::{Label, XmpMetadata};
use pr_test_support::{FakeFileSystem, FsOp};

const PHOTO: &str = r"C:\photos\a.cr3";
const JPEG: &str = r"C:\photos\a.jpg";
const SIDECAR: &str = r"C:\photos\a.xmp";
const SETTINGS: &str = r"C:\data\metadata-settings.json";

/// A read never replaces a file.
struct NoReplacer;

impl FileReplacer for NoReplacer {
    fn is_read_only(&self, _path: &Path) -> io::Result<bool> {
        Err(io::Error::from(ErrorKind::Unsupported))
    }

    fn replace(&self, _target: &Path, _replacement: &Path, _displaced: &Path) -> io::Result<()> {
        Err(io::Error::from(ErrorKind::Unsupported))
    }
}

/// The production reader over a disk holding a RAW and its JPEG, with a custom name for the red label.
fn reader() -> (Arc<FakeFileSystem>, SettingsMetadataWriter) {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(PHOTO, b"x");
    disk.add_file(JPEG, b"x");
    disk.add_file(SETTINGS, br#"{"labelNames":{"red":"Rot"}}"#);
    let writer = SettingsMetadataWriter::new(
        disk.clone(),
        Arc::new(NoReplacer),
        Arc::new(SystemClock),
        SETTINGS.into(),
        r"C:\data\xmp-backup".into(),
    );
    (disk, writer)
}

const RED_SIDECAR: &str = concat!(
    r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">"#,
    r#"<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Label="Rot"/>"#,
    "</rdf:RDF></x:xmpmeta>"
);

#[test]
fn a_read_without_a_sidecar_loads_no_settings_and_lists_no_folder() {
    let (disk, writer) = reader();
    for photo in [PHOTO, JPEG] {
        assert_eq!(writer.read(photo), Some(XmpMetadata::default()), "{photo}");
    }
    assert_eq!(disk.count(FsOp::OpenRead), 2);
    assert_eq!(disk.count(FsOp::ReadText), 0);
    assert_eq!(disk.count(FsOp::EnumerateFiles), 0);
}

#[test]
fn a_read_with_a_sidecar_uses_the_label_names_of_the_settings_file() {
    let (disk, writer) = reader();
    disk.add_file(SIDECAR, RED_SIDECAR.as_bytes());
    assert_eq!(writer.read(PHOTO).and_then(|values| values.label), Some(Label::Red));
    assert_eq!(disk.count(FsOp::OpenRead), 1);
    assert_eq!(disk.count(FsOp::ReadText), 1);
}

#[test]
fn a_sidecar_that_cannot_be_read_keeps_the_known_values() {
    let (disk, writer) = reader();
    disk.add_file(SIDECAR, RED_SIDECAR.as_bytes());
    disk.fail(FsOp::OpenRead, SIDECAR, ErrorKind::PermissionDenied);
    assert_eq!(writer.read(PHOTO), None);
}
