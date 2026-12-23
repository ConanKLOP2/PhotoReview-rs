//! R7b: what a JPEG write reports about the file, and what follows from it: the fingerprint of an edit stays, a cache
//! entry moves to its new key and an Undo of an earlier Move still knows the photo. Rust-only, no C# counterpart.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock};
use pr_core::caching::lru::BoundedLruCache;
use pr_core::metadata::{
    BackupStore, JpegXmpError, LabelNames, Rating, SidecarError, SidecarWriter, WriteOutcome, XmpChange,
};
use pr_core::model::FileOperationType;
use pr_core::settings::metadata_settings::MIN_BACKUP_CAP_BYTES;
use pr_test_support::FakeFileSystem;

use crate::undo_support::{BinMode, Fixture, group_result, member, plus_secs, single_result, write_time};

const IMAGE: &str = r"C:\photos\a.jpg";

/// `ReplaceFileW` on the in-memory disk.
struct MoveReplacer(Arc<FakeFileSystem>);

impl FileReplacer for MoveReplacer {
    fn is_read_only(&self, _path: &Path) -> io::Result<bool> {
        Ok(false)
    }

    fn replace(&self, target: &Path, replacement: &Path, displaced: &Path) -> io::Result<()> {
        self.0.move_file(target, displaced)?;
        self.0.move_file(replacement, target)
    }
}

fn segment(code: u8, payload: &[u8]) -> Vec<u8> {
    let length = u16::try_from(payload.len() + 2).unwrap();
    [&[0xFF, code][..], &length.to_be_bytes(), payload].concat()
}

fn xmp(rating: u8) -> Vec<u8> {
    let packet = format!(
        "http://ns.adobe.com/xap/1.0/\0<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF \
         xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description \
         xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmp:Rating=\"{rating}\"/></rdf:RDF></x:xmpmeta>"
    );
    segment(0xE1, packet.as_bytes())
}

fn frame() -> Vec<u8> {
    segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0])
}

fn jpeg(parts: &[Vec<u8>]) -> Vec<u8> {
    [
        vec![0xFF, 0xD8],
        parts.concat(),
        segment(0xDA, &[1, 1, 0, 0, 63, 0]),
        vec![7, 0xFF, 0xD9],
    ]
    .concat()
}

fn writer(disk: &Arc<FakeFileSystem>) -> SidecarWriter {
    let file_system: Arc<dyn FileSystem> = disk.clone();
    let backups = BackupStore::new(
        file_system.clone(),
        PathBuf::from(r"C:\data\xmp-backup"),
        MIN_BACKUP_CAP_BYTES,
    );
    SidecarWriter::new(
        file_system,
        Arc::new(MoveReplacer(disk.clone())),
        Arc::new(SystemClock),
        backups,
    )
}

fn stars(n: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(n).unwrap())
}

#[test]
fn a_jpeg_write_reports_the_stat_before_and_after_and_an_unchanged_one_none() {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(IMAGE, &jpeg(&[frame()]));
    disk.add_dir(r"C:\data");
    let before = disk.peek_stat(IMAGE).unwrap();
    let names = LabelNames::default();

    let (outcome, _, restamp) = writer(&disk)
        .write_jpeg_stamped(Path::new(IMAGE), &stars(3), &names, None)
        .unwrap();
    assert_eq!(outcome, WriteOutcome::Updated);
    let restamp = restamp.expect("restamp");
    assert_eq!(restamp.before, before);
    assert_eq!(Some(restamp.after), disk.peek_stat(IMAGE));
    assert_ne!(restamp.after.length, before.length);

    let (outcome, _, restamp) = writer(&disk)
        .write_jpeg_stamped(Path::new(IMAGE), &stars(3), &names, None)
        .unwrap();
    assert_eq!((outcome, restamp), (WriteOutcome::Unchanged, None));
}

#[test]
fn a_jpeg_whose_xmp_is_inside_the_image_data_is_left_alone() {
    let old = jpeg(&[frame(), xmp(1)]);
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(IMAGE, &old);
    disk.add_dir(r"C:\data");
    // A longer value without padding moves the bytes the edit store hashes.
    let result = writer(&disk).write_jpeg_stamped(
        Path::new(IMAGE),
        &XmpChange::Label(Some(pr_core::metadata::Label::Green)),
        &LabelNames::default(),
        None,
    );
    assert!(
        matches!(result, Err(SidecarError::Jpeg(JpegXmpError::WouldChangePicture))),
        "{result:?}"
    );
    assert_eq!(disk.file_content(IMAGE), Some(old));
}

#[test]
fn rekey_moves_an_entry_keeping_its_value_and_replaces_one_already_there() {
    let cache: BoundedLruCache<u32, u32> = BoundedLruCache::new(3, |_| 1).unwrap();
    cache.set(1, 10);
    cache.set(2, 20);
    cache.set(3, 30);
    // 1 takes the key of 3: one entry less, and it is still the least recently used.
    assert_eq!(cache.rekey(|&key| (key == 1).then_some(3)), 1);
    assert_eq!((cache.count(), cache.current_size()), (2, 2));
    assert_eq!(cache.peek(&3), Some(10));
    cache.set(4, 40);
    cache.set(5, 50);
    assert_eq!(cache.peek(&3), None, "kept its place in the order");
    assert_eq!(cache.peek(&2), Some(20));
}

const FROM: &str = r"C:\photos\a.jpg";
const TO: &str = r"C:\photos\sorted\a.jpg";

/// A Move of `FROM` to `TO` that can be undone, the file now at `TO`.
fn moved(f: &Fixture) -> pr_core::file_actions::undo::UndoService {
    f.disk.add_file_at(TO, &[1; 13], write_time());
    let mut undo = f.undo();
    undo.register(&single_result(
        true,
        FileOperationType::Move,
        FROM,
        Some(TO),
        13,
        write_time(),
    ));
    undo
}

/// Replaces the file at `TO` by one of `length` bytes written `seconds` later.
fn rewrite(
    f: &Fixture,
    length: usize,
    seconds: i64,
) -> (pr_core::abstractions::FileStat, pr_core::abstractions::FileStat) {
    let before = f.disk.peek_stat(TO).unwrap();
    f.disk
        .add_file_at(TO, &vec![2; length], plus_secs(write_time(), seconds));
    (before, f.disk.peek_stat(TO).unwrap())
}

#[test]
fn undo_of_a_move_follows_two_noted_rewrites() {
    let f = Fixture::new();
    let mut undo = moved(&f);
    let log = undo.rewrite_log();
    for (length, seconds) in [(20, 60), (25, 120)] {
        let (before, after) = rewrite(&f, length, seconds);
        log.note(TO, before, after);
    }
    let result = undo.undo_last();
    assert!(result.succeeded, "{result:?}");
    assert_eq!(f.disk.file_content(FROM).map(|bytes| bytes.len()), Some(25));
    assert_eq!(f.disk.file_content(TO), None);
}

#[test]
fn undo_of_a_move_still_refuses_a_file_the_rewrite_does_not_explain() {
    // Changed again after the noted rewrite.
    let f = Fixture::new();
    let mut undo = moved(&f);
    let (before, after) = rewrite(&f, 20, 60);
    undo.rewrite_log().note(TO, before, after);
    rewrite(&f, 30, 120);
    assert!(!undo.undo_last().succeeded);
    assert_eq!(f.disk.file_content(FROM), None);

    // What was rewritten was not the moved file any more.
    let f = Fixture::new();
    let mut undo = moved(&f);
    rewrite(&f, 40, 30);
    let (before, after) = rewrite(&f, 20, 60);
    undo.rewrite_log().note(TO, before, after);
    assert!(!undo.undo_last().succeeded);
    assert_eq!(f.disk.file_content(FROM), None);
}

#[test]
fn undo_of_a_group_move_takes_a_rewritten_member_back_too() {
    let f = Fixture::new();
    f.disk.add_file_at(TO, &[1; 13], write_time());
    f.disk.add_file_at(RAW_TO, &[3; 13], write_time());
    let mut undo = f.undo();
    undo.register_group(&group_result(
        FileOperationType::Move,
        "g",
        &[
            member(FROM, Some(TO), 13, write_time(), false),
            member(RAW_FROM, Some(RAW_TO), 13, write_time(), false),
        ],
    ));
    let (before, after) = rewrite(&f, 20, 60);
    undo.rewrite_log().note(TO, before, after);
    let result = undo.undo_last();
    assert!(result.succeeded, "{result:?}");
    assert!(f.disk.file_content(FROM).is_some() && f.disk.file_content(RAW_FROM).is_some());
}

const RAW_FROM: &str = r"C:\photos\a.cr3";
const RAW_TO: &str = r"C:\photos\sorted\a.cr3";

/// A rating written into the returned JPEG at `FROM`.
fn rate_returned(f: &Fixture, undo: &pr_core::file_actions::undo::UndoService) {
    let before = f.disk.peek_stat(FROM).unwrap();
    f.disk.add_file_at(FROM, &[4; 25], plus_secs(write_time(), 120));
    undo.rewrite_log().note(FROM, before, f.disk.peek_stat(FROM).unwrap());
}

#[test]
fn a_retried_group_move_undo_accepts_a_returned_member_rated_since() {
    // Rated only after the partial undo, or also before it.
    for rated_before in [false, true] {
        let f = Fixture::new();
        f.disk.add_file_at(TO, &[1; 13], write_time());
        f.disk.add_file_at(RAW_TO, &[3; 13], write_time());
        let mut undo = f.undo();
        undo.register_group(&group_result(
            FileOperationType::Move,
            "g",
            &[
                member(FROM, Some(TO), 13, write_time(), false),
                member(RAW_FROM, Some(RAW_TO), 13, write_time(), false),
            ],
        ));
        if rated_before {
            let (before, after) = rewrite(&f, 20, 60);
            undo.rewrite_log().note(TO, before, after);
        }
        f.fs.fail_move_of(RAW_TO, "sharing");
        assert!(!undo.undo_last().succeeded, "{rated_before}");
        rate_returned(&f, &undo);
        f.fs.reset_step();

        let result = undo.undo_last();

        assert!(result.succeeded, "{rated_before}: {result:?}");
        assert!(f.disk.file_content(RAW_FROM).is_some(), "{rated_before}");
        assert_eq!(f.disk.file_content(FROM).map(|bytes| bytes.len()), Some(25));
    }
}

#[test]
fn a_retried_group_delete_undo_accepts_a_restored_member_rated_since() {
    let f = Fixture::new();
    let mut undo = f.undo();
    undo.register_group(&group_result(
        FileOperationType::Recycle,
        "g",
        &[
            member(FROM, None, 13, write_time(), false),
            member(RAW_FROM, None, 13, write_time(), false),
        ],
    ));
    f.bin.set_mode_for(RAW_FROM, BinMode::Fail);
    assert!(!undo.undo_last().succeeded);
    rate_returned(&f, &undo);
    f.bin.clear_modes();

    let result = undo.undo_last();

    assert!(result.succeeded, "{result:?}");
    assert!(f.disk.file_content(RAW_FROM).is_some());
    assert_eq!(f.disk.file_content(FROM).map(|bytes| bytes.len()), Some(25));
}
