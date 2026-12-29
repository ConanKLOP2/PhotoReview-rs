//! Tests for the Rust-only JPEG export (docs/LIGHTROOM-PLAN.md, E6): the EXIF block and the publish routine. No WIC is
//! called here; the native encode tests are in `wic_cache_image`.
#![cfg(windows)]

use std::collections::BTreeSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pr_core::abstractions::FileSystem;
use pr_core::edit::export_name::{MergeKind, merged_file_name, merged_folder};
use pr_core::edit::srgb_icc::srgb_icc;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::metadata::{TextField, TextValues, read_text};
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_imaging::exif_parser;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::tiff;
use pr_platform_win::wic::cache_image::{EncodeError, bgrx32_to_bgr24};
use pr_platform_win::wic::export::{
    ExportContent, ExportError, PublishTarget, publish_export, publish_export_to, publish_new_file,
    publish_version_export,
};
use pr_platform_win::wic::export_exif::{ExportExif, build_export_exif, insert_exif, source_exif_block};
use pr_platform_win::wic::export_tiff::TiffContent;
use pr_test_support::raw::{self, TiffBytes, at, long, short};
use pr_test_support::{
    DISK_FULL_MESSAGE, FakeFileSystem, FaultInjectionFileSystem, FaultKind, FaultPlan, HookFileSystem, TempRoot,
};

const SOURCE: &str = r"C:\photos\a.cr3";
const TARGET: &str = r"C:\photos\Export\a.jpg";
const FOLDER: &str = r"C:\photos\Export";

/// A synthetic "encoded" JPEG: publishing only looks at its start and end markers. Longer than two write blocks.
fn jpeg() -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xD8];
    bytes.extend((0..150_000u32).map(|i| (i % 251) as u8));
    bytes.extend_from_slice(&[0xFF, 0xD9]);
    bytes
}

fn disk() -> Arc<FakeFileSystem> {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(SOURCE, b"original");
    disk
}

fn publish(file_system: &dyn FileSystem) -> Result<PathBuf, ExportError> {
    publish_export(file_system, Path::new(SOURCE), &jpeg(), &CancelToken::new())
}

/// The tags of the IFD at `offset` of a little-endian block, and the offset of its next-IFD pointer value.
fn tags(tiff: &[u8], offset: usize) -> (BTreeSet<u16>, u32) {
    let count = usize::from(u16::from_le_bytes([tiff[offset], tiff[offset + 1]]));
    let tags = (0..count)
        .map(|i| {
            let entry = offset + 2 + i * 12;
            u16::from_le_bytes([tiff[entry], tiff[entry + 1]])
        })
        .collect();
    let next = offset + 2 + count * 12;
    (
        tags,
        u32::from_le_bytes(tiff[next..next + 4].try_into().expect("4 bytes")),
    )
}

/// The inline or LONG value of `tag` in the IFD at `offset`.
fn value_of(tiff: &[u8], offset: usize, tag: u16) -> u32 {
    let count = usize::from(u16::from_le_bytes([tiff[offset], tiff[offset + 1]]));
    let entry = (0..count)
        .map(|i| offset + 2 + i * 12)
        .find(|&entry| u16::from_le_bytes([tiff[entry], tiff[entry + 1]]) == tag)
        .expect("tag present");
    u32::from_le_bytes(tiff[entry + 8..entry + 12].try_into().expect("4 bytes"))
}

fn exif_ifd(tiff: &[u8]) -> usize {
    value_of(tiff, 8, 0x8769) as usize
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// SOI, `tiff` as APP1, EOI.
fn source_jpeg(tiff: &[u8]) -> Vec<u8> {
    raw::jpeg_with_exif(&[0xFF, 0xD8, 0xFF, 0xD9], tiff)
}

#[test]
fn capture_date_and_camera_fields_are_copied() {
    let tiff = build_export_exif(&source_jpeg(&raw::camera_exif_tiff()), 4000, 3000);
    let out = insert_exif(&[0xFF, 0xD8, 0xFF, 0xD9], &tiff).expect("fits");

    let summary = exif_parser::try_parse_jpeg(&out).expect("readable EXIF");
    assert_eq!(
        summary,
        exif_parser::try_parse_jpeg(&source_jpeg(&raw::camera_exif_tiff())).expect("source")
    );
    let exif = exif_ifd(&tiff);
    assert_eq!(value_of(&tiff, exif, 0xA002), 4000);
    assert_eq!(value_of(&tiff, exif, 0xA003), 3000);
}

#[test]
fn orientation_is_written_as_1() {
    let source = source_jpeg(
        &TiffBytes::new(true, 40)
            .header(8)
            .ifd(8, 0, &[short(0x0112, 6)])
            .into_vec(),
    );
    assert_eq!(exif_parser::try_read_orientation_from_jpeg(&source), Some(6));

    let out = insert_exif(&[0xFF, 0xD8, 0xFF, 0xD9], &build_export_exif(&source, 1, 1)).expect("fits");

    assert_eq!(exif_parser::try_read_orientation_from_jpeg(&out), Some(1));
}

#[test]
fn gps_maker_note_and_thumbnail_ifd_are_left_out() {
    // IFD0: Make, GPS pointer; next IFD (thumbnail) at 120. Exif IFD: MakerNote and body serial number.
    let source = TiffBytes::new(true, 260)
        .header(8)
        .ifd(8, 120, &[at(0x010F, 2, 6, 200), long(0x8769, 60), long(0x8825, 150)])
        .ifd(60, 0, &[at(0x927C, 7, 8, 210), at(0xA431, 2, 7, 220)])
        .ifd(120, 0, &[short(0x0103, 6)])
        .ifd(150, 0, &[at(0x0002, 2, 8, 230)])
        .put(200, b"Canon\0")
        .put(210, b"MAKERNOT")
        .put(220, b"SERIAL\0")
        .put(230, b"GPSHERE\0")
        .into_vec();

    let tiff = build_export_exif(&source, 10, 10);

    let (main, next) = tags(&tiff, 8);
    assert_eq!(main, BTreeSet::from([0x010F, 0x0112, 0x8769]));
    assert_eq!(next, 0);
    let (exif, exif_next) = tags(&tiff, exif_ifd(&tiff));
    assert_eq!(exif, BTreeSet::from([0x9000, 0xA001, 0xA002, 0xA003]));
    assert_eq!(exif_next, 0);
    for secret in [b"GPSHERE".as_slice(), b"MAKERNOT", b"SERIAL"] {
        assert!(!contains(&tiff, secret));
    }
}

#[test]
fn big_endian_source_values_are_converted() {
    // The source is a bare TIFF file (as most RAW formats are): the whole file is the block.
    let source = TiffBytes::new(false, 100)
        .header(8)
        .ifd(8, 0, &[long(0x8769, 30)])
        .ifd(30, 0, &[at(0x829A, 5, 1, 80), short(0x8827, 400)])
        .u32(80, 1)
        .u32(84, 250)
        .into_vec();
    assert_eq!(source_exif_block(&source), source.as_slice());

    let out = insert_exif(&[0xFF, 0xD8, 0xFF, 0xD9], &build_export_exif(&source, 1, 1)).expect("fits");

    let read = exif_parser::try_parse_jpeg(&out).expect("readable EXIF");
    let expected = exif_parser::try_parse_tiff_block(&source).expect("source");
    assert_eq!(read, expected);
}

#[test]
fn damaged_exif_still_gives_a_valid_minimal_block() {
    let minimal = build_export_exif(&[], 7, 8);
    let loops = TiffBytes::new(true, 40)
        .header(8)
        .ifd(8, 0, &[long(0x8769, 8)])
        .into_vec();
    let huge = TiffBytes::new(true, 40)
        .header(8)
        .ifd(8, 0, &[at(0x010F, 2, u32::MAX, 30)])
        .into_vec();
    let bad_offset = TiffBytes::new(true, 40).header(0xFFFF_FFF0).into_vec();
    let truncated = raw::camera_exif_tiff()[..20].to_vec();
    for block in [loops, huge, bad_offset, truncated, b"II".to_vec()] {
        assert_eq!(build_export_exif(&source_jpeg(&block), 7, 8), minimal, "{block:?}");
        assert_eq!(build_export_exif(&block, 7, 8), minimal, "{block:?}");
    }
    assert_eq!(tags(&minimal, 8).0, BTreeSet::from([0x0112, 0x8769]));
}

#[test]
fn the_kept_exif_gives_the_block_of_the_source_after_the_source_is_gone() {
    let loops = TiffBytes::new(true, 40)
        .header(8)
        .ifd(8, 0, &[long(0x8769, 8)])
        .into_vec();
    let sources = [
        source_jpeg(&raw::camera_exif_tiff()),
        raw::camera_exif_tiff(),
        source_jpeg(&loops),
        raw::camera_exif_tiff()[..20].to_vec(),
        b"II".to_vec(),
        Vec::new(),
    ];
    for source in sources {
        let kept = ExportExif::of(&source);
        let large = build_export_exif(&source, 4000, 3000);
        let small = build_export_exif(&source, 7, 8);
        drop(source);

        // One reading serves any size: writing a block changes nothing that is kept.
        assert_eq!(kept.block(4000, 3000), large);
        assert_eq!(kept.block(7, 8), small);
    }
}

#[test]
fn source_without_tiff_structure_has_no_camera_tags() {
    assert!(source_exif_block(b"\x89PNG\r\n\x1a\n rest of a png").is_empty());
    assert!(source_exif_block(b"II\x01\x00\x08\x00\x00\x00").is_empty());
}

#[test]
fn exif_goes_after_a_leading_app0() {
    let jfif = raw::create_minimal_jpeg(8, 8);
    let out = insert_exif(&jfif, b"II").expect("fits");

    assert_eq!(out[..20], jfif[..20]);
    assert_eq!(out[20..30], *b"\xFF\xE1\x00\x0AExif\0\0");
    assert_eq!(out[30..32], *b"II");
    assert_eq!(out[32..], jfif[20..]);
}

#[test]
fn insert_refuses_non_jpeg_cut_app0_and_oversize_block() {
    assert_eq!(insert_exif(b"PNG", b"II"), None);
    assert_eq!(insert_exif(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10], b"II"), None);
    assert_eq!(insert_exif(&[0xFF, 0xD8, 0xFF, 0xD9], &vec![0; 0xFFFF - 7]), None);
    assert!(insert_exif(&[0xFF, 0xD8, 0xFF, 0xD9], &vec![0; 0xFFFF - 8]).is_some());
}

#[test]
fn publish_writes_into_export_and_leaves_the_source_unchanged() {
    let disk = disk();
    let before = disk.peek_stat(SOURCE);

    assert_eq!(publish(disk.as_ref()).expect("published"), PathBuf::from(TARGET));

    assert_eq!(disk.file_content(TARGET), Some(jpeg()));
    assert_eq!(disk.file_content(SOURCE).as_deref(), Some(&b"original"[..]));
    assert_eq!(disk.peek_stat(SOURCE), before);
    assert_eq!(disk.all_files(), vec![PathBuf::from(SOURCE), PathBuf::from(TARGET)]);
}

#[test]
fn taken_names_get_a_number_and_are_not_overwritten() {
    let disk = disk();
    disk.add_file(TARGET, b"first");
    disk.add_dir(r"C:\photos\Export\a (2).jpg");

    let written = publish(disk.as_ref()).expect("published");

    assert_eq!(written, PathBuf::from(r"C:\photos\Export\a (3).jpg"));
    assert_eq!(disk.file_content(TARGET).as_deref(), Some(&b"first"[..]));
}

#[test]
fn incomplete_jpeg_is_refused_before_any_write() {
    let disk = disk();

    let result = publish_export(
        disk.as_ref(),
        Path::new(SOURCE),
        &vec![0xFF, 0xD8, 0x00],
        &CancelToken::new(),
    );

    assert!(matches!(result, Err(ExportError::BadContent)));
    assert!(!disk.directory_exists(Path::new(FOLDER)));
}

#[test]
fn cancel_before_start_creates_nothing() {
    let disk = disk();
    let cancel = CancelToken::new();
    cancel.cancel();

    let result = publish_export(disk.as_ref(), Path::new(SOURCE), &jpeg(), &cancel);

    assert!(matches!(result, Err(ExportError::Canceled)));
    assert!(!disk.directory_exists(Path::new(FOLDER)));
}

type Publication = dyn Fn(&dyn FileSystem, &CancelToken) -> Result<PathBuf, ExportError>;

fn publish_with_fault(disk: &Arc<FakeFileSystem>, kind: &str, fault: FaultKind) -> Result<PathBuf, ExportError> {
    run_with_fault(disk, kind, fault, &|file_system, cancel| {
        publish_export(file_system, Path::new(SOURCE), &jpeg(), cancel)
    })
}

/// Runs `publication` over a fault injector with one fault at the first mutating call of `kind`.
fn run_with_fault(
    disk: &Arc<FakeFileSystem>,
    kind: &str,
    fault: FaultKind,
    publication: &Publication,
) -> Result<PathBuf, ExportError> {
    // A healthy run on a twin disk finds the number of the call to fail.
    let twin = self::disk();
    if disk.directory_exists(Path::new(FOLDER)) {
        twin.add_dir(FOLDER);
    }
    let counter = FaultInjectionFileSystem::new(twin);
    counter.arm(None);
    publication(&counter, &CancelToken::new()).expect("healthy run");
    let at = 1 + counter
        .kinds()
        .iter()
        .position(|k| k == kind)
        .unwrap_or_else(|| panic!("no {kind} in {:?}", counter.kinds()));

    let faulty = FaultInjectionFileSystem::new(Arc::clone(disk));
    let cancel = CancelToken::new();
    let hook = cancel.clone();
    faulty.set_cancel_hook(Some(Arc::new(move || hook.cancel())));
    faulty.arm(Some(FaultPlan { at, kind: fault }));
    publication(&faulty, &cancel)
}

fn assert_only_the_source_is_left(disk: &FakeFileSystem) {
    assert_eq!(disk.all_files(), vec![PathBuf::from(SOURCE)]);
    assert!(
        !disk.directory_exists(Path::new(FOLDER)),
        "the folder this call created is removed"
    );
}

#[test]
fn cancel_during_the_write_publishes_nothing_and_cleans_up() {
    let disk = disk();

    let result = publish_with_fault(&disk, "append", FaultKind::CancelAfter);

    assert!(matches!(result, Err(ExportError::Canceled)), "{result:?}");
    assert_only_the_source_is_left(&disk);
}

#[test]
fn disk_full_leaves_no_temp_and_no_target() {
    let disk = disk();

    let result = publish_with_fault(&disk, "append", FaultKind::FailPartial);

    assert!(
        matches!(&result, Err(ExportError::Io(error)) if error.to_string() == DISK_FULL_MESSAGE),
        "{result:?}"
    );
    assert_only_the_source_is_left(&disk);
}

#[test]
fn failed_rename_removes_the_temp() {
    let disk = disk();

    // A move within one folder is numbered as a "rename" by the injector.
    let result = publish_with_fault(&disk, "rename", FaultKind::FailOnce);

    assert!(matches!(result, Err(ExportError::Io(_))), "{result:?}");
    assert_only_the_source_is_left(&disk);
}

#[test]
fn existing_export_folder_is_kept_after_a_failure() {
    let disk = disk();
    disk.add_dir(FOLDER);

    let result = publish_with_fault(&disk, "rename", FaultKind::FailOnce);

    assert!(result.is_err());
    assert!(disk.directory_exists(Path::new(FOLDER)));
    assert_eq!(disk.all_files(), vec![PathBuf::from(SOURCE)]);
}

#[test]
fn missing_photo_folder_is_not_created_again() {
    let disk = Arc::new(FakeFileSystem::new());

    let result = publish(disk.as_ref());

    assert!(matches!(result, Err(ExportError::Io(_))), "{result:?}");
    assert!(!disk.directory_exists(Path::new(r"C:\photos")));
    assert!(disk.all_files().is_empty());
}

/// A disk on which another export removes the still empty `Export` folder right before the first temp file is opened.
/// With `fail_retry` the second open fails.
fn folder_removed_before_open(disk: &Arc<FakeFileSystem>, fail_retry: bool) -> HookFileSystem {
    let hooked = HookFileSystem::new(Arc::clone(disk));
    let other = Arc::clone(disk);
    let opens = AtomicUsize::new(0);
    hooked.set_open_append_hook(Some(Arc::new(move |_: &Path| {
        if opens.fetch_add(1, Ordering::SeqCst) == 0 {
            assert!(other.try_delete_empty_directory(Path::new(FOLDER)));
            None
        } else {
            fail_retry.then(|| io::Error::other("disk failure"))
        }
    })));
    hooked
}

#[test]
fn export_folder_removed_before_the_temp_is_opened_is_made_again() {
    let disk = disk();
    disk.add_dir(FOLDER);

    let written = publish(&folder_removed_before_open(&disk, false)).expect("published");

    assert_eq!(written, PathBuf::from(TARGET));
    assert_eq!(disk.file_content(TARGET), Some(jpeg()));
    assert_eq!(disk.all_files(), vec![PathBuf::from(SOURCE), PathBuf::from(TARGET)]);
}

#[test]
fn folder_made_again_is_removed_when_the_export_then_fails() {
    let disk = disk();
    disk.add_dir(FOLDER);

    let result = publish(&folder_removed_before_open(&disk, true));

    assert!(matches!(result, Err(ExportError::Io(_))), "{result:?}");
    assert_only_the_source_is_left(&disk);
}

#[test]
fn real_file_system_never_overwrites() {
    let root = TempRoot::new("export");
    let source = root.join("a.jpg");
    std::fs::write(&source, b"original").expect("source");
    let publish = |byte: u8| {
        let bytes = vec![0xFF, 0xD8, byte, 0xFF, 0xD9];
        publish_export(&PhysicalFileSystem, &source, &bytes, &CancelToken::new())
    };

    let first = publish(1).expect("first");
    let second = publish(2).expect("second");

    assert!(first.ends_with(r"Export\a.jpg"), "{first:?}");
    assert!(second.ends_with(r"Export\a (2).jpg"), "{second:?}");
    assert_eq!(std::fs::read(&first).expect("first"), [0xFF, 0xD8, 1, 0xFF, 0xD9]);
    assert_eq!(std::fs::read(&second).expect("second"), [0xFF, 0xD8, 2, 0xFF, 0xD9]);
    assert_eq!(std::fs::read(&source).expect("source"), b"original");
    assert_eq!(std::fs::read_dir(root.join("Export")).expect("folder").count(), 2);
}

const MERGED: &str = r"C:\photos\Merged";
const MERGED_TARGET: &str = r"C:\photos\Merged\a-blend.jpg";

fn publish_merged(
    file_system: &dyn FileSystem,
    reference: &Path,
    cancel: &CancelToken,
) -> Result<PathBuf, ExportError> {
    let folder = merged_folder(reference).expect("folder");
    let names = |attempt| merged_file_name(reference, MergeKind::Blend, attempt);
    publish_new_file(file_system, &folder, &names, &jpeg(), cancel)
}

fn merge_with_fault(disk: &Arc<FakeFileSystem>, kind: &str, fault: FaultKind) -> Result<PathBuf, ExportError> {
    run_with_fault(disk, kind, fault, &|file_system, cancel| {
        publish_merged(file_system, Path::new(SOURCE), cancel)
    })
}

fn assert_no_merged_output(disk: &FakeFileSystem) {
    assert_eq!(disk.all_files(), vec![PathBuf::from(SOURCE)]);
    assert!(
        !disk.directory_exists(Path::new(MERGED)),
        "the folder this call created is removed"
    );
}

#[test]
fn merged_picture_never_replaces_an_existing_name() {
    let disk = disk();
    disk.add_file(MERGED_TARGET, b"first");
    disk.add_dir(r"C:\photos\Merged\a-blend (2).jpg");

    let written = publish_merged(disk.as_ref(), Path::new(SOURCE), &CancelToken::new()).expect("published");

    assert_eq!(written, PathBuf::from(r"C:\photos\Merged\a-blend (3).jpg"));
    assert_eq!(disk.file_content(&written), Some(jpeg()));
    assert_eq!(disk.file_content(MERGED_TARGET).as_deref(), Some(&b"first"[..]));
    assert_eq!(disk.file_content(SOURCE).as_deref(), Some(&b"original"[..]));
}

#[test]
fn merged_picture_disk_full_leaves_nothing() {
    let disk = disk();

    let result = merge_with_fault(&disk, "append", FaultKind::FailPartial);

    assert!(matches!(result, Err(ExportError::Io(_))), "{result:?}");
    assert_no_merged_output(&disk);
}

#[test]
fn merged_picture_cancelled_during_the_write_leaves_nothing() {
    let disk = disk();

    let result = merge_with_fault(&disk, "append", FaultKind::CancelAfter);

    assert!(matches!(result, Err(ExportError::Canceled)), "{result:?}");
    assert_no_merged_output(&disk);
}

#[test]
fn no_name_to_give_is_refused_before_any_write() {
    let disk = disk();

    let result = publish_new_file(
        disk.as_ref(),
        Path::new(MERGED),
        &|_| None,
        &jpeg(),
        &CancelToken::new(),
    );

    assert!(matches!(result, Err(ExportError::SourcePath)), "{result:?}");
    assert_no_merged_output(&disk);
}

#[test]
fn merged_picture_is_published_into_a_long_path() {
    let root = TempRoot::new("merge-long");
    let folder = (0..6).fold(root.path().to_path_buf(), |path, _| path.join("d".repeat(50)));
    std::fs::create_dir_all(&folder).expect("deep folder");
    let reference = folder.join("a.jpg");
    std::fs::write(&reference, b"original").expect("reference");
    let publish = || publish_merged(&PhysicalFileSystem, &reference, &CancelToken::new());

    let first = publish().expect("first");
    let second = publish().expect("second");

    assert!(first.as_os_str().len() > 300, "{first:?}");
    assert!(first.ends_with(r"Merged\a-blend.jpg"), "{first:?}");
    assert!(second.ends_with(r"Merged\a-blend (2).jpg"), "{second:?}");
    assert_eq!(std::fs::read(&first).expect("first"), jpeg());
    assert_eq!(std::fs::read(&second).expect("second"), jpeg());
    assert_eq!(std::fs::read(&reference).expect("reference"), b"original");
    assert_eq!(std::fs::read_dir(folder.join("Merged")).expect("folder").count(), 2);
}

#[test]
fn merged_exif_drops_the_shot_values_and_keeps_date_camera_and_lens() {
    let source = TiffBytes::new(true, 480)
        .header(8)
        .ifd(
            8,
            0,
            &[
                at(0x010F, 2, 6, 400),
                at(0x0110, 2, 6, 410),
                short(0x0112, 6),
                at(0x0132, 2, 20, 420),
                long(0x8769, 100),
                long(0x8825, 460),
            ],
        )
        .ifd(
            100,
            0,
            &[
                at(0x829A, 5, 1, 300),
                at(0x829D, 5, 1, 308),
                short(0x8827, 400),
                at(0x9003, 2, 20, 420),
                at(0x9204, 10, 1, 316),
                short(0x9209, 1),
                at(0x920A, 5, 1, 324),
                short(0xA402, 2),
                short(0xA405, 50),
                at(0xA434, 2, 6, 440),
            ],
        )
        .put(400, b"Canon\0")
        .put(410, b"Model\0")
        .put(420, b"2026:01:02 03:04:05\0")
        .put(440, b"RF 50\0")
        .into_vec();
    let (full_exif, _) = {
        let full = build_export_exif(&source, 10, 10);
        tags(&full, exif_ifd(&full))
    };
    assert!(full_exif.is_superset(&BTreeSet::from([0x829A, 0x829D, 0x8827, 0x920A, 0xA405])));

    let tiff = ExportExif::of(&source).without_shot_values().block(10, 10);

    let (main, _) = tags(&tiff, 8);
    assert_eq!(main, BTreeSet::from([0x010F, 0x0110, 0x0112, 0x0132, 0x8769]));
    let (exif, _) = tags(&tiff, exif_ifd(&tiff));
    assert_eq!(exif, BTreeSet::from([0x9000, 0x9003, 0xA001, 0xA002, 0xA003, 0xA434]));
    assert_eq!(value_of(&tiff, 8, 0x0112), 1);
    for kept in [b"Canon".as_slice(), b"Model", b"2026:01:02 03:04:05", b"RF 50"] {
        assert!(contains(&tiff, kept));
    }
}

#[test]
fn a_version_export_takes_its_own_names_and_replaces_nothing() {
    let disk = disk();
    disk.add_file(TARGET, b"keep");
    let publish =
        || publish_version_export(disk.as_ref(), Path::new(SOURCE), 2, &jpeg(), &CancelToken::new()).expect("publish");

    assert_eq!(publish(), PathBuf::from(r"C:\photos\Export\a v2.jpg"));
    assert_eq!(publish(), PathBuf::from(r"C:\photos\Export\a v2 (2).jpg"));
    assert!(disk.file_exists(Path::new(TARGET)));
}

/// Called before each piece [`Pieces`] writes, with the number of the pass (from 1) and of the piece (from 0).
type BeforePiece = Box<dyn Fn(usize, usize) -> io::Result<()>>;

/// [`jpeg`] written in pieces of 10 000 bytes, so that the first 64 KiB block ends inside the seventh piece.
struct Pieces {
    before: BeforePiece,
    passes: AtomicUsize,
    /// Added to the length the content claims.
    extra: u64,
}

impl Pieces {
    fn new(before: impl Fn(usize, usize) -> io::Result<()> + 'static) -> Self {
        Self {
            before: Box::new(before),
            passes: AtomicUsize::new(0),
            extra: 0,
        }
    }

    /// Cancels the returned token before the ninth piece of pass `at`, and records the last piece that pass reached.
    fn canceling(at: usize) -> (Self, CancelToken, Arc<AtomicUsize>) {
        let cancel = CancelToken::new();
        let hook = cancel.clone();
        let reached = Arc::new(AtomicUsize::new(0));
        let last = Arc::clone(&reached);
        let content = Self::new(move |pass, piece| {
            if pass == at {
                last.fetch_max(piece, Ordering::SeqCst);
                if piece == 8 {
                    hook.cancel();
                }
            }
            Ok(())
        });
        (content, cancel, reached)
    }
}

impl ExportContent for Pieces {
    fn byte_len(&self) -> u64 {
        jpeg().len() as u64 + self.extra
    }

    fn write_to(&self, out: &mut dyn Write) -> io::Result<()> {
        let pass = self.passes.fetch_add(1, Ordering::SeqCst) + 1;
        for (index, piece) in jpeg().chunks(10_000).enumerate() {
            (self.before)(pass, index)?;
            out.write_all(piece)?;
        }
        Ok(())
    }

    fn is_complete(&self) -> bool {
        true
    }

    fn extension(&self) -> &'static str {
        "jpg"
    }
}

fn publish_content(
    file_system: &dyn FileSystem,
    content: &dyn ExportContent,
    cancel: &CancelToken,
) -> Result<PathBuf, ExportError> {
    publish_export(file_system, Path::new(SOURCE), content, cancel)
}

#[test]
fn a_content_written_in_pieces_across_blocks_gives_the_same_file() {
    let disk = disk();
    let content = Pieces::new(|_, _| Ok(()));

    let written = publish_content(disk.as_ref(), &content, &CancelToken::new()).expect("published");

    assert_eq!(disk.file_content(&written), Some(jpeg()));
    assert_eq!(content.passes.load(Ordering::SeqCst), 2, "written, then checked");
}

#[test]
fn cancel_in_the_middle_of_the_write_or_of_the_check_publishes_nothing() {
    // The write stops at the next full block, inside the fourteenth piece; the check at the next piece it is given.
    for (pass, last_piece) in [(1, 13), (2, 8)] {
        let disk = disk();
        let (content, cancel, reached) = Pieces::canceling(pass);

        let result = publish_content(disk.as_ref(), &content, &cancel);

        assert!(matches!(result, Err(ExportError::Canceled)), "{pass}: {result:?}");
        assert_eq!(content.passes.load(Ordering::SeqCst), pass);
        assert_eq!(reached.load(Ordering::SeqCst), last_piece, "{pass}");
        assert_only_the_source_is_left(&disk);
    }
}

#[test]
fn a_content_that_fails_gives_its_error_and_leaves_nothing() {
    for failing in [1, 2] {
        let disk = disk();
        let content = Pieces::new(move |pass, piece| {
            if pass == failing && piece == 8 {
                Err(io::Error::other("content failure"))
            } else {
                Ok(())
            }
        });

        let result = publish_content(disk.as_ref(), &content, &CancelToken::new());

        assert!(
            matches!(&result, Err(ExportError::Io(error)) if error.to_string() == "content failure"),
            "{failing}: {result:?}"
        );
        assert_only_the_source_is_left(&disk);
    }
}

/// A disk on which the temp file is changed by `change` right before it is read back.
fn changed_before_the_check(disk: &Arc<FakeFileSystem>, change: fn(&mut Vec<u8>)) -> HookFileSystem {
    let hooked = HookFileSystem::new(Arc::clone(disk));
    let other = Arc::clone(disk);
    hooked.set_open_read_hook(Some(Arc::new(move |temp: &Path| {
        let mut bytes = other.file_content(temp).expect("temp file");
        change(&mut bytes);
        other.add_file(temp, &bytes);
        None
    })));
    hooked
}

#[test]
fn a_temp_file_that_differs_is_not_published() {
    let changes: [fn(&mut Vec<u8>); 4] = [
        |bytes| bytes[70_000] ^= 1,
        |bytes| bytes.truncate(bytes.len() - 1),
        |bytes| bytes.truncate(65_536),
        |bytes| bytes.push(0),
    ];
    for (index, change) in changes.into_iter().enumerate() {
        let disk = disk();

        let result = publish(&changed_before_the_check(&disk, change));

        assert!(matches!(result, Err(ExportError::Verify)), "{index}: {result:?}");
        assert_only_the_source_is_left(&disk);
    }
}

#[test]
fn a_content_of_another_length_than_it_claims_is_not_published() {
    let disk = disk();
    let mut content = Pieces::new(|_, _| Ok(()));
    content.extra = 1;

    let result = publish_content(disk.as_ref(), &content, &CancelToken::new());

    assert!(matches!(result, Err(ExportError::Verify)), "{result:?}");
    assert_only_the_source_is_left(&disk);
}

#[test]
fn a_temp_file_that_cannot_be_read_back_is_an_io_error() {
    let disk = disk();
    let hooked = HookFileSystem::new(Arc::clone(&disk));
    hooked.set_open_read_hook(Some(Arc::new(|_: &Path| Some(io::Error::other("read failure")))));

    let result = publish(&hooked);

    assert!(matches!(result, Err(ExportError::Io(_))), "{result:?}");
    assert_only_the_source_is_left(&disk);
}

#[test]
fn a_name_taken_by_another_export_during_the_rename_moves_on() {
    let disk = disk();
    let hooked = HookFileSystem::new(Arc::clone(&disk));
    let other = Arc::clone(&disk);
    let moves = AtomicUsize::new(0);
    hooked.set_move_hook(Some(Arc::new(move |_: &Path, target: &Path| {
        if moves.fetch_add(1, Ordering::SeqCst) == 0 {
            other.add_file(target, b"the other export");
        }
        None
    })));

    let written = publish(&hooked).expect("published");

    assert_eq!(written, PathBuf::from(r"C:\photos\Export\a (2).jpg"));
    assert_eq!(disk.file_content(&written), Some(jpeg()));
    assert_eq!(disk.file_content(TARGET).as_deref(), Some(&b"the other export"[..]));
    assert_eq!(disk.all_files().len(), 3, "no temp file is left");
}

// ---- TIFF ----

/// Pixels whose channels differ from each other and from pixel to pixel.
fn gradient(width: i32, height: i32, layout: PixelLayout) -> Arc<PixelBuffer> {
    let mut pixels = PixelBuffer::allocate(width, height, layout).expect("allocate");
    for (index, byte) in pixels.bytes_mut().expect("bytes").iter_mut().enumerate() {
        *byte = (index % 251) as u8;
    }
    Arc::new(pixels)
}

fn tiff_of(pixels: &Arc<PixelBuffer>, sixteen: bool, source: &[u8]) -> TiffContent {
    TiffContent::new(Arc::clone(pixels), sixteen, &ExportExif::of(source)).expect("tiff")
}

fn bytes_of(content: &dyn ExportContent) -> Vec<u8> {
    let mut bytes = Vec::new();
    content.write_to(&mut bytes).expect("write");
    bytes
}

/// The value of `tag` of the IFD at `ifd`, as the reader of the app sees it.
fn value_span(file: &[u8], ifd: usize, tag: u16) -> Option<&[u8]> {
    let ifd = i32::try_from(ifd).expect("offset");
    (0..i32::from(tiff::read_u16(file, ifd, true)))
        .map(|index| ifd + 2 + index * 12)
        .find(|&entry| tiff::read_u16(file, entry, true) == tag)
        .and_then(|entry| {
            let field_type = tiff::read_u16(file, entry + 2, true);
            let count = tiff::read_u32(file, entry + 4, true);
            tiff::try_get_value_span(file, entry, field_type, count, true)
        })
}

/// The SHORT or LONG values of `tag` in IFD0.
fn numbers(file: &[u8], tag: u16) -> Vec<u32> {
    let value = value_span(file, 8, tag).expect("tag");
    let ifd_entry = (0..usize::from(tiff::read_u16(file, 8, true)))
        .map(|index| 10 + index * 12)
        .find(|&entry| u16::from_le_bytes([file[entry], file[entry + 1]]) == tag)
        .expect("entry");
    if file[ifd_entry + 2] == 3 {
        value
            .chunks_exact(2)
            .map(|word| u32::from(u16::from_le_bytes([word[0], word[1]])))
            .collect()
    } else {
        value
            .chunks_exact(4)
            .map(|word| u32::from_le_bytes(word.try_into().expect("4 bytes")))
            .collect()
    }
}

/// The bytes of all strips, checked to follow each other up to the end of the file.
fn strips(file: &[u8]) -> Vec<u8> {
    let offsets = numbers(file, 273);
    let counts = numbers(file, 279);
    assert_eq!(offsets.len(), counts.len());
    let mut end = offsets[0] as usize;
    let mut data = Vec::new();
    for (&offset, &count) in offsets.iter().zip(&counts) {
        assert_eq!(offset as usize, end);
        end += count as usize;
        data.extend_from_slice(&file[offset as usize..end]);
    }
    assert_eq!(end, file.len());
    data
}

/// The RGB of the pixels, as the JPEG path gives them to its encoder (BGR), with the channels swapped.
fn rgb_of_the_jpeg_path(pixels: &PixelBuffer) -> Vec<u8> {
    let source = pixels.bytes().expect("bytes");
    let mut bgr = vec![0; source.len() / 4 * 3];
    bgrx32_to_bgr24(source, &mut bgr).expect("fits");
    bgr.chunks_exact_mut(3).for_each(<[u8]>::reverse);
    bgr
}

#[test]
fn a_tiff_holds_the_pixels_of_the_jpeg_path_in_8_and_16_bits() {
    for (width, height) in [(1, 1), (3, 2), (5, 7), (301, 211)] {
        let pixels = gradient(width, height, PixelLayout::Bgr32);
        let rgb = rgb_of_the_jpeg_path(&pixels);
        for sixteen in [false, true] {
            let content = tiff_of(&pixels, sixteen, &[]);
            let file = bytes_of(&content);

            assert!(content.is_complete());
            assert_eq!(content.byte_len(), file.len() as u64);
            assert_eq!(content.extension(), "tif");
            assert_eq!(bytes_of(&content), file, "a second writing gives the same bytes");
            assert_eq!(&file[..4], b"II*\0");
            assert_eq!(numbers(&file, 256), [width as u32]);
            assert_eq!(numbers(&file, 257), [height as u32]);
            assert_eq!(numbers(&file, 258), [if sixteen { 16 } else { 8 }; 3]);
            assert_eq!(numbers(&file, 277), [3]);
            let expected: Vec<u8> = if sixteen {
                rgb.iter()
                    .flat_map(|&value| (u16::from(value) * 257).to_le_bytes())
                    .collect()
            } else {
                rgb.clone()
            };
            assert_eq!(strips(&file), expected, "{width}x{height} {sixteen}");
        }
    }
}

#[test]
fn a_half_transparent_picture_keeps_the_colours_the_jpeg_path_encodes() {
    let mut pixels = PixelBuffer::allocate(2, 1, PixelLayout::Pbgra32).expect("allocate");
    pixels
        .bytes_mut()
        .expect("bytes")
        .copy_from_slice(&[10, 20, 30, 128, 40, 50, 60, 0]);
    let pixels = Arc::new(pixels);

    let file = bytes_of(&tiff_of(&pixels, false, &[]));

    assert_eq!(strips(&file), [30, 20, 10, 60, 50, 40]);
    assert_eq!(strips(&file), rgb_of_the_jpeg_path(&pixels));
}

#[test]
fn a_tiff_names_its_profile_and_keeps_only_the_listed_exif() {
    let source = TiffBytes::new(true, 260)
        .header(8)
        .ifd(8, 0, &[at(0x010F, 2, 6, 200), long(0x8769, 60), long(0x8825, 150)])
        .ifd(60, 0, &[at(0x927C, 7, 8, 210), at(0xA431, 2, 7, 220)])
        .ifd(150, 0, &[at(0x0002, 2, 8, 230)])
        .put(200, b"Canon\0")
        .put(210, b"MAKERNOT")
        .put(220, b"SERIAL\0")
        .put(230, b"GPSHERE\0")
        .into_vec();
    let pixels = gradient(3, 2, PixelLayout::Bgr32);

    let file = bytes_of(&tiff_of(&pixels, false, &source));

    let (main, next) = tags(&file, 8);
    assert_eq!(next, 0);
    assert_eq!(
        main,
        BTreeSet::from([
            256, 257, 258, 259, 262, 271, 273, 274, 277, 278, 279, 282, 283, 284, 296, 0x8769, 34675
        ])
    );
    let listed: Vec<u16> = (0..usize::from(tiff::read_u16(&file, 8, true)))
        .map(|index| u16::from_le_bytes([file[10 + index * 12], file[11 + index * 12]]))
        .collect();
    assert!(listed.is_sorted(), "{listed:?}");
    let (exif, exif_next) = tags(&file, exif_ifd(&file));
    assert_eq!(exif_next, 0);
    assert_eq!(exif, BTreeSet::from([0x9000, 0xA001, 0xA002, 0xA003]));
    assert_eq!(value_of(&file, exif_ifd(&file), 0xA002), 3);
    assert_eq!(value_span(&file, 8, 34675), Some(srgb_icc().as_slice()));
    assert_eq!(
        value_span(&file, 8, 282),
        Some([96u32.to_le_bytes(), 1u32.to_le_bytes()].concat().as_slice())
    );
    for secret in [b"GPSHERE".as_slice(), b"MAKERNOT", b"SERIAL"] {
        assert!(!contains(&file, secret));
    }
}

#[test]
fn a_picture_that_would_pass_4_gib_is_refused_without_reading_it() {
    // 40000 x 40000 x 3 bytes. The buffer has no memory behind it.
    let pixels = Arc::new(PixelBuffer::unallocated_for_tests(40_000, 40_000, PixelLayout::Bgr32));

    let result = TiffContent::new(pixels, false, &ExportExif::of(&[]));

    assert!(
        matches!(result, Err(ExportError::Encode(EncodeError::TooLarge { .. }))),
        "{result:?}"
    );
}

#[test]
fn a_picture_whose_pixels_fit_in_4_gib_but_whose_file_does_not_is_refused() {
    // 5 x 286331153 x 3 bytes is exactly u32::MAX, so only the header and the directories pass the limit.
    let pixels = Arc::new(PixelBuffer::unallocated_for_tests(5, 286_331_153, PixelLayout::Bgr32));

    let result = TiffContent::new(pixels, false, &ExportExif::of(&[]));

    assert!(
        matches!(
            result,
            Err(ExportError::Encode(EncodeError::TooLarge { byte_count })) if byte_count > i64::from(u32::MAX)
        ),
        "{result:?}"
    );
}

#[test]
fn a_tiff_is_published_as_tif_and_an_existing_one_is_kept() {
    let disk = disk();
    let content = tiff_of(&gradient(301, 211, PixelLayout::Bgr32), true, &[]);

    let first = publish_content(disk.as_ref(), &content, &CancelToken::new()).expect("first");
    let version =
        publish_version_export(disk.as_ref(), Path::new(SOURCE), 2, &content, &CancelToken::new()).expect("version");
    let second = publish_content(disk.as_ref(), &content, &CancelToken::new()).expect("second");

    assert_eq!(first, PathBuf::from(r"C:\photos\Export\a.tif"));
    assert_eq!(version, PathBuf::from(r"C:\photos\Export\a v2.tif"));
    assert_eq!(second, PathBuf::from(r"C:\photos\Export\a (2).tif"));
    assert_eq!(disk.file_content(&first), Some(bytes_of(&content)));
}

#[test]
fn a_tiff_that_fails_or_is_changed_on_disk_leaves_nothing() {
    // Longer than several write blocks.
    let content = tiff_of(&gradient(301, 211, PixelLayout::Bgr32), false, &[]);
    for (kind, fault) in [
        ("append", FaultKind::FailPartial),
        ("append", FaultKind::CancelAfter),
        ("rename", FaultKind::FailOnce),
    ] {
        let disk = disk();

        let result = run_with_fault(&disk, kind, fault, &|file_system, cancel| {
            publish_export(
                file_system,
                Path::new(SOURCE),
                &tiff_of(&gradient(301, 211, PixelLayout::Bgr32), false, &[]),
                cancel,
            )
        });

        assert!(result.is_err(), "{kind}: {result:?}");
        assert_only_the_source_is_left(&disk);
    }
    let disk = disk();
    let changed = changed_before_the_check(&disk, |bytes| bytes[70_000] ^= 1);

    let result = publish_content(&changed, &content, &CancelToken::new());

    assert!(matches!(result, Err(ExportError::Verify)), "{result:?}");
    assert_only_the_source_is_left(&disk);
}

/// A JPEG source whose IFD0 has the Artist and Copyright given, each ending in NUL and longer than the four bytes
/// that would be stored in the entry itself.
fn source_with_authors(artist: &[u8], copyright: &[u8]) -> Vec<u8> {
    let length = |value: &[u8]| u32::try_from(value.len()).expect("short");
    source_jpeg(
        &TiffBytes::new(true, 200)
            .header(8)
            .ifd(
                8,
                0,
                &[at(0x013B, 2, length(artist), 60), at(0x8298, 2, length(copyright), 120)],
            )
            .put(60, artist)
            .put(120, copyright)
            .into_vec(),
    )
}

fn creator_of(name: &str) -> TextValues {
    let mut texts = TextValues::default();
    texts.values[TextField::Creator.index()] = vec![name.to_owned()];
    texts
}

/// The texts of the XMP segment that follows the Exif segment of `jpeg`, and that Exif block.
fn xmp_and_exif(jpeg: &[u8]) -> (TextValues, &[u8]) {
    let block = exif_parser::find_exif_tiff_block(jpeg);
    // SOI, marker, length, "Exif\0\0".
    let at = 12 + block.len();
    assert_eq!(jpeg[at..at + 2], [0xFF, 0xE1]);
    let length = usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
    let segment = &jpeg[at + 4..at + 2 + length];
    let packet = segment.strip_prefix(b"http://ns.adobe.com/xap/1.0/\0").expect("XMP");
    (read_text(packet).expect("parses"), block)
}

fn jpeg_of(exif: &ExportExif) -> Vec<u8> {
    exif.insert_into(&[0xFF, 0xD8, 0xFF, 0xD9], 4, 4).expect("fits")
}

#[test]
fn artist_and_copyright_of_the_source_go_into_ifd0_and_the_xmp() {
    // A lone Latin-1 copyright sign is not UTF-8.
    let source = source_with_authors(b" Ann \0", b"\xA9 Ann\0");
    let exif = ExportExif::of(&source).with_texts(TextValues::default()).expect("fits");

    let out = jpeg_of(&exif);

    let (texts, block) = xmp_and_exif(&out);
    assert_eq!(texts.get(TextField::Creator), ["Ann"]);
    assert_eq!(texts.get(TextField::Copyright), ["\u{a9} Ann"]);
    assert_eq!(value_span(block, 8, 0x013B), Some(b"Ann\0".as_slice()));
    assert_eq!(value_span(block, 8, 0x8298), Some(b"\xA9 Ann\0".as_slice()));
}

#[test]
fn a_long_copyright_of_the_source_is_taken_whole() {
    let long = "c".repeat(300);
    let source = TiffBytes::new(true, 400)
        .header(8)
        .ifd(8, 0, &[at(0x8298, 2, 301, 60)])
        .put(60, long.as_bytes())
        .into_vec();

    let exif = ExportExif::of(&source).with_texts(TextValues::default()).expect("fits");

    let out = jpeg_of(&exif);
    assert_eq!(xmp_and_exif(&out).0.get(TextField::Copyright), [long]);
}

#[test]
fn a_creator_from_elsewhere_keeps_the_artist_of_the_source_out() {
    let source = source_with_authors(b"Camera Owner\0", b"      \0");

    let exif = ExportExif::of(&source).with_texts(creator_of("Ann")).expect("fits");
    let out = jpeg_of(&exif);

    let (texts, block) = xmp_and_exif(&out);
    assert_eq!(texts, creator_of("Ann"));
    let (main, _) = tags(block, 8);
    assert!(!main.contains(&0x013B) && !main.contains(&0x8298), "{main:?}");
    assert!(!contains(&out, b"Camera Owner"));
}

#[test]
fn without_any_text_an_export_has_the_bytes_it_had() {
    let empty = [0xFF, 0xD8, 0xFF, 0xD9];
    for source in [
        source_jpeg(&raw::camera_exif_tiff()),
        source_with_authors(b"     \0", b"     \0"),
        Vec::new(),
    ] {
        let plain = insert_exif(&empty, &build_export_exif(&source, 4, 4)).expect("fits");
        let exif = ExportExif::of(&source).with_texts(TextValues::default()).expect("fits");
        assert_eq!(jpeg_of(&exif), plain);

        let pixels = gradient(3, 2, PixelLayout::Bgr32);
        let tiff = TiffContent::new(Arc::clone(&pixels), false, &exif).expect("tiff");
        assert_eq!(bytes_of(&tiff), bytes_of(&tiff_of(&pixels, false, &source)));
    }
}

#[test]
fn a_tiff_holds_the_xmp_in_tag_700_and_keeps_its_tags_in_order() {
    let exif = ExportExif::of(&source_with_authors(b"Ann Lee\0", b"(c) Ann\0"))
        .with_texts(TextValues::default())
        .expect("fits");
    let pixels = gradient(3, 2, PixelLayout::Bgr32);

    let file = bytes_of(&TiffContent::new(Arc::clone(&pixels), false, &exif).expect("tiff"));

    let packet = value_span(&file, 8, 700).expect("XMP");
    let texts = read_text(packet).expect("parses");
    assert_eq!(texts.get(TextField::Creator), ["Ann Lee"]);
    assert_eq!(texts.get(TextField::Copyright), ["(c) Ann"]);
    let order: Vec<u16> = (0..i32::from(tiff::read_u16(&file, 8, true)))
        .map(|index| tiff::read_u16(&file, 10 + index * 12, true))
        .collect();
    assert!(order.is_sorted(), "{order:?}");
    assert_eq!(strips(&file), rgb_of_the_jpeg_path(&pixels));
}

#[test]
fn a_chosen_folder_and_pattern_take_the_export_and_nothing_is_replaced() {
    let disk = disk();
    disk.add_file(r"D:\out\2026_a.jpg", b"mine");
    let target = PublishTarget {
        folder: Some(Path::new(r"D:\out")),
        name_pattern: Some("{date}_{name}"),
        date: Some("2026"),
        number: None,
    };

    let written = publish_export_to(
        disk.as_ref(),
        Path::new(SOURCE),
        target,
        None,
        &jpeg(),
        &CancelToken::new(),
    )
    .expect("published");

    assert_eq!(written, PathBuf::from(r"D:\out\2026_a (2).jpg"));
    assert_eq!(disk.file_content(r"D:\out\2026_a.jpg").as_deref(), Some(&b"mine"[..]));
    assert!(!disk.directory_exists(Path::new(FOLDER)));
}

#[test]
fn the_folder_of_the_photo_as_target_never_replaces_the_photo() {
    let disk = disk();
    let source = r"C:\photos\a.jpg";
    disk.add_file(source, b"camera");
    let target = PublishTarget {
        folder: Some(Path::new(r"C:\photos")),
        ..PublishTarget::default()
    };

    let written = publish_export_to(
        disk.as_ref(),
        Path::new(source),
        target,
        None,
        &jpeg(),
        &CancelToken::new(),
    )
    .expect("published");

    assert_eq!(written, PathBuf::from(r"C:\photos\a (2).jpg"));
    assert_eq!(disk.file_content(source).as_deref(), Some(&b"camera"[..]));
}

#[test]
fn an_unavailable_chosen_folder_is_an_error_and_nothing_is_made() {
    for folder in [r"E:\gone", "relative", SOURCE] {
        let disk = disk();
        let target = PublishTarget {
            folder: Some(Path::new(folder)),
            ..PublishTarget::default()
        };

        let result = publish_export_to(
            disk.as_ref(),
            Path::new(SOURCE),
            target,
            None,
            &jpeg(),
            &CancelToken::new(),
        );

        assert!(matches!(result, Err(ExportError::FolderUnavailable(_))), "{folder}");
        assert!(!disk.directory_exists(Path::new(folder)), "{folder}");
        assert!(!disk.directory_exists(Path::new(FOLDER)), "{folder}");
    }
}

#[test]
fn the_capture_date_comes_from_the_exif_of_the_source() {
    let date = |text: &[u8]| {
        let source = TiffBytes::new(true, 200)
            .header(8)
            .ifd(8, 0, &[long(0x8769, 40)])
            .ifd(40, 0, &[at(0x9003, 2, 20, 100)])
            .put(100, text)
            .into_vec();
        ExportExif::of(&source).capture_date()
    };
    assert_eq!(date(b"2026:01:02 03:04:05\0").as_deref(), Some("2026-01-02"));
    assert_eq!(date(b"0000:00:00 00:00:00\0"), None);
    assert_eq!(date(b"yesterday at noon..\0"), None);
    assert_eq!(ExportExif::of(&[]).capture_date(), None);
}

#[test]
fn a_name_that_a_raw_or_a_sidecar_in_the_folder_owns_is_taken() {
    for neighbour in ["a.cr2", "A.NEF", "a.xmp", "a.acr", "a.jpg.xmp", "a.dng"] {
        let disk = disk();
        disk.add_file(format!(r"{FOLDER}\{neighbour}"), b"theirs");

        let written = publish(disk.as_ref()).expect("published");

        assert_eq!(written, PathBuf::from(r"C:\photos\Export\a (2).jpg"), "{neighbour}");
    }
    // Other base names, and pictures that do not take a JPEG's sidecar along, leave the name free.
    let disk = disk();
    for neighbour in ["ab.cr2", "a (9).xmp", "a.png", "a.cr2.xmp"] {
        disk.add_file(format!(r"{FOLDER}\{neighbour}"), b"theirs");
    }
    assert_eq!(publish(disk.as_ref()).expect("published"), PathBuf::from(TARGET));
}

#[test]
fn a_merged_dng_does_not_take_an_orphaned_sidecar() {
    let disk = disk();
    disk.add_file(r"C:\photos\Merged\a-hdr.xmp", b"theirs");
    let source = Path::new(SOURCE);
    let folder = merged_folder(source).expect("folder");

    let written = publish_new_file(
        disk.as_ref(),
        &folder,
        &|attempt| merged_file_name(source, MergeKind::Hdr, attempt),
        &jpeg(),
        &CancelToken::new(),
    )
    .expect("published");

    assert_eq!(written, PathBuf::from(r"C:\photos\Merged\a-hdr (2).dng"));
}

#[test]
fn only_old_temp_files_of_our_own_shape_are_swept() {
    let disk = disk();
    let old = DateTimeUtc::parse_json("2020-01-01T00:00:00Z").expect("time").0;
    let stale = format!(r"{FOLDER}\.export-12-1000-0.tmp");
    disk.add_file_at(&stale, b"left by a crash", old);
    // Old by its name, written just now.
    let written_now = format!(r"{FOLDER}\.export-12-1000-1.tmp");
    disk.add_file_at(&written_now, b"in use", DateTimeUtc::now());
    let kept = [
        // Made far in the future, by its name.
        ".export-12-99999999999999999999-0.tmp",
        ".export-12-1000.tmp",
        ".export-12-1000-0-0.tmp",
        ".export-a-1000-0.tmp",
        ".export-12-1000-0.tmp.bak",
        "export-12-1000-0.tmp",
        "holiday.tmp",
    ]
    .map(|name| format!(r"{FOLDER}\{name}"));
    for path in &kept {
        disk.add_file_at(path, b"theirs", old);
    }

    publish(disk.as_ref()).expect("published");

    assert!(!disk.file_exists(Path::new(&stale)));
    assert!(disk.file_exists(Path::new(&written_now)));
    for path in &kept {
        assert!(disk.file_exists(Path::new(path)), "{path}");
    }
}
