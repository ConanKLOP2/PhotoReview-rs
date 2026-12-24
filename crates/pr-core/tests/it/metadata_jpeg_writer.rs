//! Writing XMP inside a JPEG (R7) over the in-memory disk. Rust-only, no C# counterpart. The JPEGs are synthetic:
//! the segment structure is real, the image data is one byte that tells two "photos" apart.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pr_core::abstractions::{FileSystem, SystemClock};
use pr_core::metadata::{
    BackupStore, JpegXmpError, LabelNames, Rating, Replaced, SidecarError, SidecarWriter, WriteOutcome, XmpChange,
    XmpError, patch_jpeg, read_jpeg_xmp,
};
use pr_core::settings::metadata_settings::MIN_BACKUP_CAP_BYTES;
use pr_test_support::{FakeFileSystem, FaultInjectionFileSystem, FaultKind, FaultPlan, FsOp, HookFileSystem};

use crate::metadata_writer::{Failure, FakeReplacer};

const IMAGE: &str = r"C:\photos\a.jpg";
const BACKUPS: &str = r"C:\data\xmp-backup";
const HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

fn segment(code: u8, payload: &[u8]) -> Vec<u8> {
    let length = u16::try_from(payload.len() + 2).unwrap();
    [&[0xFF, code][..], &length.to_be_bytes(), payload].concat()
}

fn packet(rating: u8) -> String {
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
         <rdf:Description xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmp:Rating=\"{rating}\"/></rdf:RDF></x:xmpmeta>"
    )
}

fn xmp(packet: &str) -> Vec<u8> {
    segment(0xE1, &[HEADER, packet.as_bytes()].concat())
}

/// A JPEG with the segments `extra` before its tables and `pixel` as its image data.
fn jpeg_with(extra: &[Vec<u8>], pixel: u8) -> Vec<u8> {
    [
        vec![0xFF, 0xD8],
        extra.concat(),
        segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]),
        segment(0xDA, &[1, 1, 0, 0, 63, 0]),
        vec![pixel, 0xFF, 0xD9],
    ]
    .concat()
}

fn jpeg(rating: u8, pixel: u8) -> Vec<u8> {
    jpeg_with(&[xmp(&packet(rating))], pixel)
}

fn stars(n: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(n).unwrap())
}

fn replaced(previous: u8, written: u8) -> Replaced {
    Replaced::Value {
        previous: stars(previous),
        written: stars(written),
    }
}

struct Rig {
    disk: Arc<FakeFileSystem>,
    replacer: Arc<FakeReplacer>,
}

impl Rig {
    fn new(photo: &[u8]) -> Self {
        let disk = Arc::new(FakeFileSystem::new());
        disk.add_file(IMAGE, photo);
        disk.add_dir(r"C:\data");
        let replacer = Arc::new(FakeReplacer {
            disk: disk.clone(),
            ..Default::default()
        });
        Self { disk, replacer }
    }

    fn writer_on(&self, file_system: Arc<dyn FileSystem>) -> SidecarWriter {
        let backups = BackupStore::new(file_system.clone(), PathBuf::from(BACKUPS), MIN_BACKUP_CAP_BYTES);
        SidecarWriter::new(file_system, self.replacer.clone(), Arc::new(SystemClock), backups)
    }

    fn writer(&self) -> SidecarWriter {
        self.writer_on(self.disk.clone())
    }

    fn write(&self, change: XmpChange) -> Result<(WriteOutcome, Replaced), SidecarError> {
        write(&self.writer(), change)
    }

    fn photo(&self) -> Vec<u8> {
        self.disk.file_content(IMAGE).unwrap()
    }

    /// Everything in the folder of the photo.
    fn photo_files(&self) -> BTreeSet<String> {
        self.disk
            .all_files()
            .into_iter()
            .filter(|path| path.parent() == Some(Path::new(r"C:\photos")))
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    fn backups(&self, extension: &str) -> Vec<Vec<u8>> {
        self.disk
            .all_files()
            .into_iter()
            .filter(|path| path.starts_with(BACKUPS) && path.extension().is_some_and(|e| e == extension))
            .map(|path| self.disk.file_content(path).unwrap())
            .collect()
    }

    /// Another program saves inside the swap window (`saves[n]` before swap `n`).
    fn save_before_swaps(&self, saves: Vec<Vec<u8>>) {
        let mut saves = saves.into_iter();
        *self.replacer.before.lock().unwrap() = Some(Box::new(move |disk: &FakeFileSystem| {
            if let Some(bytes) = saves.next() {
                disk.add_file(IMAGE, &bytes);
            }
        }));
    }
}

fn write(writer: &SidecarWriter, change: XmpChange) -> Result<(WriteOutcome, Replaced), SidecarError> {
    writer.write_jpeg_replacing(Path::new(IMAGE), &change, &LabelNames::default(), None)
}

fn alone() -> BTreeSet<String> {
    ["a.jpg".to_owned()].into()
}

fn patched(photo: &[u8], change: &XmpChange) -> Vec<u8> {
    patch_jpeg(photo, change, &LabelNames::default(), "2030-01-01T00:00:00Z")
        .unwrap()
        .unwrap()
}

#[test]
fn write_jpeg_changes_only_the_xmp_and_backs_the_old_packet_up() {
    let old = jpeg(2, 1);
    let rig = Rig::new(&old);
    assert_eq!(rig.write(stars(4)).unwrap(), (WriteOutcome::Updated, replaced(2, 4)));
    assert_eq!(rig.photo(), patched(&old, &stars(4)));
    assert_eq!(rig.photo_files(), alone());
    assert_eq!(rig.backups("xmp"), [packet(2).into_bytes()]);
    assert_eq!(rig.backups("path"), [format!("{IMAGE}\n").into_bytes()]);
}

#[test]
fn write_jpeg_without_xmp_inserts_a_segment_and_makes_no_backup() {
    let rig = Rig::new(&jpeg_with(&[], 1));
    assert_eq!(rig.write(stars(3)).unwrap(), (WriteOutcome::Updated, replaced(0, 3)));
    let values = read_jpeg_xmp(rig.disk.as_ref(), IMAGE, &LabelNames::default()).unwrap();
    assert_eq!(values.rating, Rating::new(3));
    assert!(rig.backups("xmp").is_empty());
    assert_eq!(rig.photo_files(), alone());
}

#[test]
fn write_jpeg_that_changes_nothing_touches_nothing() {
    for (photo, change) in [(jpeg(2, 1), stars(2)), (jpeg_with(&[], 1), stars(0))] {
        let rig = Rig::new(&photo);
        rig.disk.reset_counts();
        assert_eq!(rig.write(change).unwrap(), (WriteOutcome::Unchanged, Replaced::Nothing));
        assert_eq!(rig.disk.count(FsOp::OpenAppend), 0);
        assert_eq!(rig.replacer.calls.load(Ordering::SeqCst), 0);
        assert_eq!(rig.photo(), photo);
    }
}

#[test]
fn write_jpeg_with_an_expected_value_guards_the_undo() {
    let rig = Rig::new(&jpeg(2, 1));
    let writer = rig.writer();
    let replacing = |change: XmpChange, expected: XmpChange| {
        writer.write_jpeg_replacing(Path::new(IMAGE), &change, &LabelNames::default(), Some(&expected))
    };
    write(&writer, stars(4)).unwrap();
    let written = rig.photo();
    assert!(matches!(replacing(stars(2), stars(5)), Err(SidecarError::NotExpected)));
    assert_eq!(rig.photo(), written);
    assert_eq!(replacing(stars(2), stars(4)).unwrap().1, replaced(4, 2));
    assert_eq!(rig.photo(), jpeg(2, 1));

    rig.disk.add_file(IMAGE, &jpeg_with(&[], 1));
    assert!(matches!(replacing(stars(2), stars(0)), Err(SidecarError::NotExpected)));
}

#[test]
fn write_jpeg_refuses_read_only_missing_ambiguous_oversized_and_other_files() {
    let old = jpeg(2, 1);
    let rig = Rig::new(&old);

    rig.replacer.read_only.store(true, Ordering::SeqCst);
    assert!(matches!(rig.write(stars(4)), Err(SidecarError::ReadOnly)));
    rig.replacer.read_only.store(false, Ordering::SeqCst);

    let other =
        rig.writer()
            .write_jpeg_replacing(Path::new(r"C:\photos\a.cr3"), &stars(4), &LabelNames::default(), None);
    assert!(matches!(other, Err(SidecarError::Jpeg(JpegXmpError::NotJpeg))));

    rig.disk
        .set_stored_file_names_override(Some(vec!["a.jpg".to_owned(), "A.jpg".to_owned()]));
    assert!(matches!(rig.write(stars(4)), Err(SidecarError::Ambiguous)));
    rig.disk.set_stored_file_names_override(None);

    let small = rig.writer().with_max_jpeg_bytes(old.len() - 1);
    assert!(matches!(
        write(&small, stars(4)),
        Err(SidecarError::Jpeg(JpegXmpError::FileTooLarge))
    ));
    assert_eq!(rig.photo(), old);
    let exact = rig.writer().with_max_jpeg_bytes(old.len());
    assert_eq!(write(&exact, stars(4)).unwrap().0, WriteOutcome::Updated);

    rig.disk.delete(Path::new(IMAGE)).unwrap();
    assert!(matches!(rig.write(stars(4)), Err(SidecarError::ImageMissing)));
    assert!(rig.photo_files().is_empty());
}

#[test]
fn write_jpeg_refused_files_stay_byte_for_byte() {
    let one = xmp(&packet(2));
    let mpf = segment(0xE2, b"MPF\0MM\0*\0\0\0\x08\0\0");
    let cases = [
        ("damaged", jpeg(2, 1)[..20].to_vec(), JpegXmpError::Damaged),
        (
            "signed",
            jpeg_with(&[segment(0xEB, b"JP\0\x01")], 1),
            JpegXmpError::Signed,
        ),
        (
            "extended",
            jpeg_with(&[segment(0xE1, b"http://ns.adobe.com/xmp/extension/\0x")], 1),
            JpegXmpError::ExtendedXmp,
        ),
        ("two", jpeg_with(&[one.clone(), one], 1), JpegXmpError::SeveralXmp),
        ("pictures", jpeg_with(&[mpf], 1), JpegXmpError::MultiPicture),
    ];
    for (case, photo, why) in cases {
        let rig = Rig::new(&photo);
        let result = rig.write(stars(4));
        assert!(
            matches!(&result, Err(SidecarError::Jpeg(error)) if *error == why),
            "{case}: {result:?}"
        );
        assert_eq!(rig.photo(), photo, "{case}");
        assert_eq!(rig.photo_files(), alone(), "{case}");
    }

    let photo = jpeg_with(&[xmp("<!DOCTYPE x []><x/>")], 1);
    let rig = Rig::new(&photo);
    assert!(matches!(rig.write(stars(4)), Err(SidecarError::Xmp(XmpError::Dtd))));
    assert_eq!(rig.photo(), photo);
}

#[test]
fn write_jpeg_without_a_backup_changes_nothing() {
    let old = jpeg(2, 1);
    let rig = Rig::new(&old);
    let hooks = Arc::new(HookFileSystem::new(rig.disk.clone()));
    hooks.set_open_append_hook(Some(Arc::new(|path: &Path| {
        path.starts_with(BACKUPS).then(|| io::Error::other("disk full"))
    })));
    let result = write(&rig.writer_on(hooks), stars(4));
    assert!(matches!(result, Err(SidecarError::Backup(_))), "{result:?}");
    assert_eq!(rig.photo(), old);
    assert_eq!(rig.photo_files(), alone());
}

#[test]
fn write_jpeg_fault_at_every_step_keeps_the_old_or_the_new_photo() {
    let old = jpeg(2, 1);
    let new = patched(&old, &stars(4));
    for kind in [
        FaultKind::FailOnce,
        FaultKind::FailUnauthorized,
        FaultKind::FailPartial,
        FaultKind::CrashBefore,
        FaultKind::CrashAfter,
    ] {
        let mut injected = 0;
        for at in 1.. {
            let rig = Rig::new(&old);
            let faults = Arc::new(FaultInjectionFileSystem::new(rig.disk.clone()));
            faults.arm(Some(FaultPlan { at, kind }));
            let result = write(&rig.writer_on(faults.clone()), stars(4));
            if faults.kinds().len() < at {
                break;
            }
            if !kind.applies(&faults.kinds()[at - 1]) {
                continue;
            }
            injected += 1;
            let context = format!("{kind:?} at {at} ({:?}): {result:?}", faults.kinds());
            let now = rig.photo();
            assert!(now == new || (now == old && result.is_err()), "{context}");
            // A dead process cannot clean up.
            if !matches!(kind, FaultKind::CrashBefore | FaultKind::CrashAfter) {
                assert_eq!(rig.photo_files(), alone(), "{context}");
            }
        }
        assert!(injected > 0, "{kind:?}");
    }
}

#[test]
fn write_jpeg_temp_file_that_reads_back_differently_is_refused() {
    let old = jpeg(2, 1);
    let rig = Rig::new(&old);
    let hooks = Arc::new(HookFileSystem::new(rig.disk.clone()));
    let disk = rig.disk.clone();
    hooks.set_open_read_hook(Some(Arc::new(move |path: &Path| {
        if !path.starts_with(BACKUPS) && path.extension().is_some_and(|e| e == "tmp") {
            disk.add_file(path, b"other bytes");
        }
        None
    })));
    let result = write(&rig.writer_on(hooks), stars(4));
    assert!(
        matches!(result, Err(SidecarError::Jpeg(JpegXmpError::Unverified))),
        "{result:?}"
    );
    assert_eq!(rig.photo(), old);
    assert_eq!(rig.photo_files(), alone());
}

/// Another program saves a photo with pixel `n` just before the writer checks it again, `times` times.
fn change_before_check(rig: &Rig, times: usize) -> Arc<HookFileSystem> {
    let hooks = Arc::new(HookFileSystem::new(rig.disk.clone()));
    let disk = rig.disk.clone();
    let reads = AtomicUsize::new(0);
    hooks.set_open_read_hook(Some(Arc::new(move |path: &Path| {
        if path == Path::new(IMAGE) {
            // Reads come in pairs (first read, check).
            let n = reads.fetch_add(1, Ordering::SeqCst) + 1;
            if n % 2 == 0 && n / 2 <= times {
                disk.add_file(IMAGE, &jpeg(1, u8::try_from(n).unwrap()));
            }
        }
        None
    })));
    hooks
}

#[test]
fn write_jpeg_external_change_is_retried_once() {
    let rig = Rig::new(&jpeg(2, 1));
    let hooks = change_before_check(&rig, 1);
    assert_eq!(write(&rig.writer_on(hooks), stars(4)).unwrap().1, replaced(1, 4));
    assert_eq!(rig.photo(), patched(&jpeg(1, 2), &stars(4)));
    assert_eq!(rig.photo_files(), alone());

    let rig = Rig::new(&jpeg(2, 1));
    let hooks = change_before_check(&rig, 2);
    let result = write(&rig.writer_on(hooks), stars(4));
    assert!(matches!(result, Err(SidecarError::Changed)), "{result:?}");
    assert_eq!(rig.photo(), jpeg(1, 4));
    assert_eq!(rig.photo_files(), alone());
    assert_eq!(rig.replacer.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn write_jpeg_save_inside_the_swap_window_is_put_back_and_rated() {
    let rig = Rig::new(&jpeg(2, 1));
    rig.save_before_swaps(vec![jpeg(1, 2)]);
    assert_eq!(rig.write(stars(4)).unwrap().0, WriteOutcome::Updated);
    assert_eq!(rig.photo(), patched(&jpeg(1, 2), &stars(4)));
    assert_eq!(rig.photo_files(), alone());
}

#[test]
fn write_jpeg_two_saves_during_the_put_back_are_both_kept() {
    let rig = Rig::new(&jpeg(2, 1));
    rig.save_before_swaps(vec![jpeg(1, 2), jpeg(1, 3)]);
    let result = rig.write(stars(4));
    let Err(SidecarError::Stranded { kept, .. }) = result else {
        panic!("{result:?}");
    };
    assert_eq!(rig.photo(), jpeg(1, 3), "the newest save is the photo");
    assert_eq!(rig.disk.file_content(kept).unwrap(), jpeg(1, 2));
}

#[test]
fn write_jpeg_failed_swap_keeps_the_original_and_no_temp_file() {
    let old = jpeg(2, 1);
    for failure in [Failure::Untouched, Failure::Renamed] {
        let rig = Rig::new(&old);
        *rig.replacer.failure.lock().unwrap() = failure;
        assert!(matches!(rig.write(stars(4)), Err(SidecarError::Io(_))));
        assert_eq!(rig.photo(), old);
        assert_eq!(rig.photo_files(), alone());
    }
}

#[test]
fn write_jpeg_failed_put_back_never_deletes_another_programs_photo() {
    // Only this write's own file is left over: it goes.
    let rig = Rig::new(&jpeg(2, 1));
    rig.save_before_swaps(vec![jpeg(1, 2)]);
    *rig.replacer.failure.lock().unwrap() = Failure::Renamed;
    rig.replacer.sound_calls.store(1, Ordering::SeqCst);
    let result = rig.write(stars(4));
    assert!(matches!(result, Err(SidecarError::Io(_))), "{result:?}");
    assert_eq!(rig.photo(), jpeg(1, 2));
    assert_eq!(rig.photo_files(), alone());

    // An older save of the other program is left over: it stays and is named.
    let rig = Rig::new(&jpeg(2, 1));
    rig.save_before_swaps(vec![jpeg(1, 2), jpeg(1, 3)]);
    *rig.replacer.failure.lock().unwrap() = Failure::Renamed;
    rig.replacer.sound_calls.store(1, Ordering::SeqCst);
    let result = rig.write(stars(4));
    let Err(SidecarError::Stranded { kept, .. }) = result else {
        panic!("{result:?}");
    };
    assert_eq!(rig.photo(), jpeg(1, 3));
    assert_eq!(rig.disk.file_content(kept).unwrap(), jpeg(1, 2));
}

#[test]
fn write_jpeg_swapped_out_file_that_cannot_be_read_is_not_a_success() {
    let rig = Rig::new(&jpeg(2, 1));
    rig.save_before_swaps(vec![jpeg(1, 2)]);
    let hooks = Arc::new(HookFileSystem::new(rig.disk.clone()));
    hooks.set_open_read_hook(Some(Arc::new(|path: &Path| {
        path.extension()
            .is_some_and(|e| e == "old")
            .then(|| io::Error::other("sharing violation"))
    })));
    let result = write(&rig.writer_on(hooks), stars(4));
    let Err(SidecarError::Stranded { kept, .. }) = result else {
        panic!("{result:?}");
    };
    assert_eq!(rig.disk.file_content(kept).unwrap(), jpeg(1, 2));
    assert_eq!(rig.photo(), patched(&jpeg(2, 1), &stars(4)));
}

#[test]
fn write_jpeg_swapped_out_file_that_disappears_is_not_a_success() {
    let rig = Rig::new(&jpeg(2, 1));
    let hooks = Arc::new(HookFileSystem::new(rig.disk.clone()));
    let disk = rig.disk.clone();
    hooks.set_open_read_hook(Some(Arc::new(move |path: &Path| {
        if path.extension().is_some_and(|e| e == "old") {
            disk.delete(path).unwrap();
        }
        None
    })));
    let result = write(&rig.writer_on(hooks), stars(4));
    assert!(matches!(result, Err(SidecarError::Io(_))), "{result:?}");
}

#[test]
fn stranded_message_says_when_the_kept_file_is_a_whole_photo() {
    let message = |kept: &str| {
        SidecarError::Stranded {
            error: io::Error::other("failed"),
            kept: PathBuf::from(kept),
        }
        .to_string()
    };
    for kept in [r"C:\photos\a.jpg.0f.old", r"C:\photos\A.JPEG.0f.tmp"] {
        assert!(message(kept).contains("a full copy of the photo"), "{kept}");
    }
    for kept in [r"C:\photos\a.xmp.0f.old", r"C:\photos\a.jpg.xmp.0f.old"] {
        assert!(message(kept).contains("the XMP content"), "{kept}");
    }
}

#[test]
fn write_jpeg_that_would_grow_above_the_limit_is_refused() {
    let old = jpeg_with(&[], 1);
    let rig = Rig::new(&old);
    let writer = rig.writer().with_max_jpeg_bytes(old.len() + 100);
    let result = write(&writer, stars(3));
    assert!(
        matches!(result, Err(SidecarError::Jpeg(JpegXmpError::FileTooLarge))),
        "{result:?}"
    );
    assert_eq!(rig.photo(), old);
    assert_eq!(rig.photo_files(), alone());
    assert_eq!(rig.replacer.calls.load(Ordering::SeqCst), 0);
}
