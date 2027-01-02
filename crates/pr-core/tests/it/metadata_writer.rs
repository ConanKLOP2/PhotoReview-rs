//! Safe sidecar writer (R2) over the in-memory disk. Rust-only, no C# counterpart.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock};
use pr_core::metadata::{
    BackupStore, BackupUsage, Flag, Label, LabelNames, MAX_XMP_BYTES, Rating, Replaced, SettingsBlock,
    SettingsExpected, SettingsState, SidecarError, SidecarWriter, ToneSettings, WriteOutcome, XmpChange, XmpError,
    XmpMetadata, read, settings_state,
};
use pr_core::settings::metadata_settings::{MIN_BACKUP_CAP_BYTES, MetadataSettings, MetadataSettingsFile};
use pr_core::time::DateTimeUtc;
use pr_test_support::{FakeFileSystem, FaultInjectionFileSystem, FaultKind, FaultPlan, FsOp, HookFileSystem};

const IMAGE: &str = r"C:\photos\a.cr3";
const SIDECAR: &str = r"C:\photos\a.xmp";
const BACKUPS: &str = r"C:\data\xmp-backup";

/// A document "another program" wrote, with a setting of its own.
fn document(rating: u8, exposure: &str) -> Vec<u8> {
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\r\n <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\r\n  \
         <rdf:Description rdf:about=\"\"\r\n    xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"\r\n    \
         xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\"\r\n    xmp:Rating=\"{rating}\"\r\n    \
         crs:Exposure2012=\"{exposure}\"/>\r\n </rdf:RDF>\r\n</x:xmpmeta>\r\n"
    )
    .into_bytes()
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Failure {
    #[default]
    None,
    /// Nothing happens (`ReplaceFileW` errors 1175 and 1176).
    Untouched,
    /// The old file was already renamed away (error 1177).
    Renamed,
}

pub(crate) type Hook = Box<dyn FnMut(&FakeFileSystem) + Send>;

/// `ReplaceFileW` on the in-memory disk.
#[derive(Default)]
pub(crate) struct FakeReplacer {
    pub(crate) disk: Arc<FakeFileSystem>,
    pub(crate) failure: Mutex<Failure>,
    pub(crate) read_only: AtomicBool,
    pub(crate) before: Mutex<Option<Hook>>,
    pub(crate) calls: AtomicUsize,
    /// The failure starts after this many calls.
    pub(crate) sound_calls: AtomicUsize,
}

impl FileReplacer for FakeReplacer {
    fn is_read_only(&self, _path: &Path) -> io::Result<bool> {
        Ok(self.read_only.load(Ordering::SeqCst))
    }

    fn replace(&self, target: &Path, replacement: &Path, displaced: &Path) -> io::Result<()> {
        // Backups are swapped too; hooks and failures are about the sidecar.
        if target.starts_with(BACKUPS) {
            self.disk.move_file(target, displaced)?;
            return self.disk.move_file(replacement, target);
        }
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(hook) = self.before.lock().unwrap().as_mut() {
            hook(&self.disk);
        }
        let failure = if call < self.sound_calls.load(Ordering::SeqCst) {
            Failure::None
        } else {
            *self.failure.lock().unwrap()
        };
        match failure {
            Failure::None => {
                self.disk.move_file(target, displaced)?;
                self.disk.move_file(replacement, target)
            }
            Failure::Untouched => Err(io::Error::from_raw_os_error(1175)),
            Failure::Renamed => {
                self.disk.move_file(target, displaced)?;
                Err(io::Error::from_raw_os_error(1177))
            }
        }
    }
}

struct Rig {
    disk: Arc<FakeFileSystem>,
    replacer: Arc<FakeReplacer>,
}

impl Rig {
    fn new() -> Self {
        let disk = Arc::new(FakeFileSystem::new());
        disk.add_file(IMAGE, b"raw");
        disk.add_dir(r"C:\data");
        let replacer = Arc::new(FakeReplacer {
            disk: disk.clone(),
            ..Default::default()
        });
        Self { disk, replacer }
    }

    fn with_sidecar(bytes: &[u8]) -> Self {
        let rig = Self::new();
        rig.disk.add_file(SIDECAR, bytes);
        rig
    }

    fn writer_on(&self, file_system: Arc<dyn FileSystem>, cap: u64) -> SidecarWriter {
        let backups = BackupStore::new(file_system.clone(), PathBuf::from(BACKUPS), cap);
        SidecarWriter::new(file_system, self.replacer.clone(), Arc::new(SystemClock), backups)
    }

    fn writer(&self) -> SidecarWriter {
        self.writer_on(self.disk.clone(), MIN_BACKUP_CAP_BYTES)
    }

    fn write(&self, change: XmpChange) -> Result<WriteOutcome, SidecarError> {
        write(&self.writer(), change)
    }

    fn sidecar(&self) -> Option<Vec<u8>> {
        self.disk.file_content(SIDECAR)
    }

    /// Everything next to the photo.
    fn photo_files(&self) -> BTreeSet<String> {
        self.disk
            .all_files()
            .into_iter()
            .filter(|path| path.parent() == Some(Path::new(r"C:\photos")))
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    fn backups(&self, extension: &str) -> Vec<PathBuf> {
        self.disk
            .all_files()
            .into_iter()
            .filter(|path| path.starts_with(BACKUPS) && path.extension().is_some_and(|e| e == extension))
            .collect()
    }

    fn backup_contents(&self) -> Vec<Vec<u8>> {
        self.backups("xmp")
            .iter()
            .map(|path| self.disk.file_content(path).unwrap())
            .collect()
    }
}

fn write(writer: &SidecarWriter, change: XmpChange) -> Result<WriteOutcome, SidecarError> {
    writer.write(Path::new(IMAGE), Path::new(SIDECAR), &change, &LabelNames::default())
}

fn stars(n: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(n).unwrap())
}

fn rating(bytes: &[u8]) -> u8 {
    read(bytes, &LabelNames::default()).unwrap().rating.unwrap().stars()
}

fn both() -> BTreeSet<String> {
    ["a.cr3", "a.xmp"].map(str::to_owned).into()
}

#[test]
fn write_without_a_sidecar_creates_one() {
    let rig = Rig::new();
    assert_eq!(rig.write(XmpChange::Flag(Flag::Picked)).unwrap(), WriteOutcome::Created);
    let bytes = rig.sidecar().unwrap();
    assert_eq!(read(&bytes, &LabelNames::default()).unwrap().flag, Some(Flag::Picked));
    assert!(
        !String::from_utf8(bytes).unwrap().contains("1970-01-01"),
        "the date is set"
    );
    assert_eq!(rig.photo_files(), both());
    assert!(rig.backups("xmp").is_empty());
}

#[test]
fn clearing_without_a_sidecar_writes_nothing() {
    let rig = Rig::new();
    for change in [stars(0), XmpChange::Flag(Flag::Unflagged), XmpChange::Label(None)] {
        assert_eq!(rig.write(change).unwrap(), WriteOutcome::Unchanged);
    }
    assert_eq!(rig.sidecar(), None);
}

#[test]
fn update_keeps_other_bytes_and_backs_the_old_file_up() {
    let old = document(1, "+0.5");
    let rig = Rig::with_sidecar(&old);
    assert_eq!(rig.write(stars(4)).unwrap(), WriteOutcome::Updated);
    let expected = String::from_utf8(old.clone())
        .unwrap()
        .replace("Rating=\"1\"", "Rating=\"4\"");
    assert_eq!(rig.sidecar().unwrap(), expected.into_bytes());
    assert_eq!(rig.photo_files(), both());
    assert_eq!(rig.backup_contents(), std::slice::from_ref(&old));
    let origin = rig.disk.file_content(&rig.backups("path")[0]).unwrap();
    assert_eq!(String::from_utf8(origin).unwrap(), format!("{SIDECAR}\n"));

    // The same content edited again is one backup, not two.
    rig.disk.add_file(SIDECAR, &old);
    rig.write(stars(5)).unwrap();
    assert_eq!(rig.backups("xmp").len(), 1);
}

#[test]
fn update_that_changes_nothing_writes_nothing() {
    let rig = Rig::with_sidecar(&document(3, "0"));
    rig.disk.reset_counts();
    assert_eq!(rig.write(stars(3)).unwrap(), WriteOutcome::Unchanged);
    assert!(rig.backups("xmp").is_empty());
    assert_eq!(rig.disk.count(FsOp::OpenAppend), 0);
}

#[test]
fn refusals_leave_the_disk_alone() {
    let old = document(1, "0");
    let rig = Rig::with_sidecar(&old);

    rig.replacer.read_only.store(true, Ordering::SeqCst);
    assert!(matches!(rig.write(stars(2)), Err(SidecarError::ReadOnly)));
    rig.replacer.read_only.store(false, Ordering::SeqCst);

    let writer = rig.writer();
    let not_xmp = writer.write(Path::new(IMAGE), Path::new(IMAGE), &stars(2), &LabelNames::default());
    assert!(matches!(not_xmp, Err(SidecarError::NotASidecar)));

    let dtd = b"<!DOCTYPE x []><x/>";
    rig.disk.add_file(SIDECAR, dtd);
    assert!(matches!(rig.write(stars(2)), Err(SidecarError::Xmp(XmpError::Dtd))));
    assert_eq!(rig.sidecar().unwrap(), dtd);

    rig.disk.add_file(SIDECAR, &old);
    rig.disk.delete(Path::new(IMAGE)).unwrap();
    assert!(matches!(rig.write(stars(2)), Err(SidecarError::ImageMissing)));
    assert_eq!(rig.sidecar().unwrap(), old);
    rig.disk.delete(Path::new(SIDECAR)).unwrap();
    assert!(matches!(rig.write(stars(2)), Err(SidecarError::ImageMissing)));
    assert!(rig.photo_files().is_empty());
}

#[test]
fn a_fault_at_every_step_keeps_the_old_or_the_new_file_and_no_temp_file() {
    let old = document(1, "0");
    for existing in [true, false] {
        for kind in [
            FaultKind::FailOnce,
            FaultKind::FailUnauthorized,
            FaultKind::FailPartial,
            FaultKind::CrashBefore,
            FaultKind::CrashAfter,
        ] {
            let mut injected = 0;
            for at in 1.. {
                let rig = if existing { Rig::with_sidecar(&old) } else { Rig::new() };
                let faults = Arc::new(FaultInjectionFileSystem::new(rig.disk.clone()));
                faults.arm(Some(FaultPlan { at, kind }));
                let writer = rig.writer_on(faults.clone(), MIN_BACKUP_CAP_BYTES);
                let result = write(&writer, stars(4));
                if faults.kinds().len() < at {
                    break;
                }
                // A rename inside one folder is atomic: it cannot be cut short.
                if !kind.applies(&faults.kinds()[at - 1]) {
                    continue;
                }
                injected += 1;
                let context = format!(
                    "existing={existing} {kind:?} at {at} ({:?}): {result:?}",
                    faults.kinds()
                );
                match rig.sidecar() {
                    Some(now) if now != old => assert_eq!(rating(&now), 4, "{context}"),
                    Some(_) => assert!(existing && result.is_err(), "{context}"),
                    None => assert!(!existing && result.is_err(), "{context}"),
                }
                // A dead process cannot clean up.
                if !matches!(kind, FaultKind::CrashBefore | FaultKind::CrashAfter) {
                    let mut left = rig.photo_files();
                    left.remove("a.cr3");
                    left.remove("a.xmp");
                    assert!(left.is_empty(), "{context}: {left:?}");
                }
            }
            assert!(injected > 0, "existing={existing} {kind:?}");
        }
    }
}

#[test]
fn a_failed_swap_keeps_the_old_file_and_no_temp_file() {
    let old = document(1, "0");
    for failure in [Failure::Untouched, Failure::Renamed] {
        let rig = Rig::with_sidecar(&old);
        *rig.replacer.failure.lock().unwrap() = failure;
        assert!(matches!(rig.write(stars(4)), Err(SidecarError::Io(_))));
        assert_eq!(rig.sidecar().unwrap(), old);
        assert_eq!(rig.photo_files(), both());
    }
}

#[test]
fn a_swap_that_cannot_be_undone_says_where_the_content_is() {
    let old = document(1, "0");
    let rig = Rig::with_sidecar(&old);
    *rig.replacer.failure.lock().unwrap() = Failure::Renamed;
    // The only move of the file system itself is the one that would restore the name.
    let faults = Arc::new(HookFileSystem::new(rig.disk.clone()));
    faults.set_move_hook(Some(Arc::new(|from: &Path, _: &Path| {
        from.extension()
            .is_some_and(|e| e == "old")
            .then(|| io::Error::other("locked"))
    })));
    let result = write(&rig.writer_on(faults, MIN_BACKUP_CAP_BYTES), stars(4));
    let Err(SidecarError::Stranded { kept, .. }) = result else {
        panic!("{result:?}");
    };
    assert!(
        SidecarError::Stranded {
            error: io::Error::other("x"),
            kept: kept.clone()
        }
        .to_string()
        .contains("kept in")
    );
    assert_eq!(rig.disk.file_content(kept).unwrap(), old);
}

#[test]
fn a_failed_backup_changes_nothing() {
    let old = document(1, "0");
    let rig = Rig::with_sidecar(&old);
    let faults = Arc::new(HookFileSystem::new(rig.disk.clone()));
    faults.set_open_append_hook(Some(Arc::new(|path: &Path| {
        path.starts_with(BACKUPS).then(|| io::Error::other("disk full"))
    })));
    let result = write(&rig.writer_on(faults, MIN_BACKUP_CAP_BYTES), stars(4));
    assert!(matches!(result, Err(SidecarError::Backup(_))), "{result:?}");
    assert_eq!(rig.sidecar().unwrap(), old);
    assert_eq!(rig.photo_files(), both());
}

#[test]
fn an_unreadable_sidecar_is_not_treated_as_missing() {
    let old = document(1, "0");
    let rig = Rig::with_sidecar(&old);
    rig.disk.fail_locked(FsOp::OpenRead, SIDECAR);
    assert!(matches!(rig.write(stars(4)), Err(SidecarError::Io(_))));
    rig.disk.clear_faults();
    assert_eq!(rig.sidecar().unwrap(), old);
    assert_eq!(rig.photo_files(), both());
}

/// Another program saves just before the writer reads the sidecar the `nth` time (1-based), `times` times.
fn change_before_read(rig: &Rig, nth: usize, times: usize) -> Arc<HookFileSystem> {
    let hooks = Arc::new(HookFileSystem::new(rig.disk.clone()));
    let disk = rig.disk.clone();
    let reads = AtomicUsize::new(0);
    hooks.set_open_read_hook(Some(Arc::new(move |path: &Path| {
        if path == Path::new(SIDECAR) {
            let n = reads.fetch_add(1, Ordering::SeqCst) + 1;
            // Reads come in pairs (first read, check): the check of attempt k is read 2k.
            if n >= nth && (n - nth) % 2 == 0 && (n - nth) / 2 < times {
                disk.add_file(SIDECAR, &document(1, &format!("{n}")));
            }
        }
        None
    })));
    hooks
}

#[test]
fn an_external_change_is_retried_once_and_survives() {
    let rig = Rig::with_sidecar(&document(1, "0"));
    let hooks = change_before_read(&rig, 2, 1);
    let result = write(&rig.writer_on(hooks, MIN_BACKUP_CAP_BYTES), stars(4));
    assert_eq!(result.unwrap(), WriteOutcome::Updated);
    let now = String::from_utf8(rig.sidecar().unwrap()).unwrap();
    assert!(
        now.contains("Rating=\"4\"") && now.contains("Exposure2012=\"2\""),
        "{now}"
    );
    assert_eq!(rig.photo_files(), both());
}

#[test]
fn a_file_that_keeps_changing_is_left_alone() {
    let rig = Rig::with_sidecar(&document(1, "0"));
    let hooks = change_before_read(&rig, 2, 2);
    let result = write(&rig.writer_on(hooks, MIN_BACKUP_CAP_BYTES), stars(4));
    assert!(matches!(result, Err(SidecarError::Changed)), "{result:?}");
    assert_eq!(rig.sidecar().unwrap(), document(1, "4"));
    assert_eq!(rig.photo_files(), both());
    assert_eq!(rig.replacer.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_save_inside_the_swap_window_is_put_back_and_kept() {
    let rig = Rig::with_sidecar(&document(1, "0"));
    let mut done = false;
    *rig.replacer.before.lock().unwrap() = Some(Box::new(move |disk: &FakeFileSystem| {
        if !std::mem::replace(&mut done, true) {
            disk.add_file(SIDECAR, &document(2, "+1"));
        }
    }));
    assert_eq!(rig.write(stars(4)).unwrap(), WriteOutcome::Updated);
    assert_eq!(rig.sidecar().unwrap(), document(4, "+1"));
    assert!(rig.backup_contents().contains(&document(2, "+1")));
    assert_eq!(rig.photo_files(), both());
}

#[test]
fn a_sidecar_that_appears_while_creating_is_patched_not_overwritten() {
    let rig = Rig::new();
    let hooks = Arc::new(HookFileSystem::new(rig.disk.clone()));
    let disk = rig.disk.clone();
    hooks.set_move_hook(Some(Arc::new(move |_: &Path, to: &Path| {
        if to == Path::new(SIDECAR) && !disk.file_exists(to) {
            disk.add_file(SIDECAR, &document(2, "+1"));
        }
        None
    })));
    let result = write(&rig.writer_on(hooks, MIN_BACKUP_CAP_BYTES), stars(4));
    assert_eq!(result.unwrap(), WriteOutcome::Updated);
    assert_eq!(rig.sidecar().unwrap(), document(4, "+1"));
    assert_eq!(rig.photo_files(), both());
}

#[test]
fn the_oldest_backups_go_first_and_the_new_one_stays() {
    let rig = Rig::with_sidecar(&document(1, "new"));
    let size = document(1, "new").len() as u64;
    rig.disk.add_dir(BACKUPS);
    let filler = vec![b' '; usize::try_from(size).unwrap()];
    for (name, ticks) in [("old", 1_000), ("newer", 2_000)] {
        let path = format!(r"{BACKUPS}\{name}.xmp");
        rig.disk
            .add_file_at(&path, &filler, DateTimeUtc::from_ticks(ticks).unwrap());
        rig.disk.add_file(format!(r"{BACKUPS}\{name}.path"), b"x");
    }
    // Room for two backups.
    write(&rig.writer_on(rig.disk.clone(), size * 2), stars(4)).unwrap();
    assert!(!rig.disk.file_exists(Path::new(&format!(r"{BACKUPS}\old.xmp"))));
    assert!(!rig.disk.file_exists(Path::new(&format!(r"{BACKUPS}\old.path"))));
    assert!(rig.disk.file_exists(Path::new(&format!(r"{BACKUPS}\newer.xmp"))));
    assert_eq!(rig.backups("xmp").len(), 2);

    // A cap below one file still keeps the backup just made.
    rig.disk.add_file(SIDECAR, &document(1, "two"));
    write(&rig.writer_on(rig.disk.clone(), 1), stars(4)).unwrap();
    assert_eq!(rig.backup_contents(), [document(1, "two")]);
}

#[test]
fn metadata_settings_keep_unknown_fields_and_never_overwrite_a_newer_file() {
    let disk = FakeFileSystem::new();
    disk.add_dir(r"C:\data");
    let path = Path::new(r"C:\data\metadata-settings.json");

    let mut file = MetadataSettingsFile::load(&disk, path);
    assert_eq!(file.settings, MetadataSettings::default());
    assert!(!file.settings.rating_enabled && file.settings.carry_sidecars && !file.settings.jpeg_xmp);
    file.settings.rating_enabled = true;
    file.settings.label_names.red = "Rot".to_owned();
    file.save(&disk, path).unwrap();
    assert_eq!(MetadataSettingsFile::load(&disk, path).settings, file.settings);

    disk.add_file(
        path,
        br#"{"version":1,"future":7,"labelNames":{"purple":"Lila","red":" "},"backupCapBytes":1}"#,
    );
    let loaded = MetadataSettingsFile::load(&disk, path);
    assert_eq!(loaded.settings.label_names.red, "Red");
    assert_eq!(loaded.settings.backup_cap_bytes, MIN_BACKUP_CAP_BYTES);
    loaded.save(&disk, path).unwrap();
    let text = String::from_utf8(disk.file_content(path).unwrap()).unwrap();
    assert!(
        text.contains("\"future\": 7") && text.contains("\"purple\": \"Lila\""),
        "{text}"
    );

    // A file that cannot be understood may say "off": the defaults, but with sidecar carrying off.
    let careful = MetadataSettings {
        carry_sidecars: false,
        ..MetadataSettings::default()
    };
    for damaged in [&br#"{"version":2,"ratingEnabled":true}"#[..], b"{oops", b"[]", b""] {
        disk.add_file(path, damaged);
        let loaded = MetadataSettingsFile::load(&disk, path);
        assert_eq!(loaded.settings, careful);
        assert!(!loaded.is_writable());
        assert!(loaded.save(&disk, path).is_err());
        assert_eq!(disk.file_content(path).unwrap(), damaged);
    }
}

/// A default in place of a lost value could delete backups (the cap) or write another label text, so the file counts as damaged.
#[test]
fn metadata_settings_with_a_field_of_the_wrong_type_are_left_alone() {
    let disk = FakeFileSystem::new();
    disk.add_dir(r"C:\data");
    let path = Path::new(r"C:\data\metadata-settings.json");
    for damaged in [
        r#"{"version":1,"backupCapBytes":"2000000000"}"#,
        r#"{"version":1,"backupCapBytes":2.5e9}"#,
        r#"{"version":1,"backupCapBytes":-1}"#,
        r#"{"version":1,"labelNames":["Rot"]}"#,
        r#"{"version":1,"labelNames":{"red":7}}"#,
        r#"{"version":1,"ratingEnabled":"true"}"#,
        r#"{"version":1,"carrySidecars":0}"#,
        r#"{"version":1,"jpegXmp":null}"#,
    ] {
        disk.add_file(path, damaged.as_bytes());
        let loaded = MetadataSettingsFile::load(&disk, path);
        assert!(!loaded.is_writable(), "{damaged}");
        assert!(loaded.save(&disk, path).is_err(), "{damaged}");
        assert_eq!(disk.file_content(path).unwrap(), damaged.as_bytes());
    }
}

#[test]
fn metadata_settings_carry_sidecars_is_on_unless_the_file_says_or_may_say_off() {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_dir(r"C:\data");
    let path = Path::new(r"C:\data\metadata-settings.json");
    let carries = |fs: &dyn FileSystem| MetadataSettingsFile::load(fs, path).settings.carry_sidecars;
    assert!(carries(&*disk), "no file");

    for (content, expected) in [
        (&br#"{"version":1}"#[..], true),
        (br#"{"version":1,"carrySidecars":true}"#, true),
        (b"\xEF\xBB\xBF{\"carrySidecars\":false}", false),
        (br#"{"version":1,"carrySidecars":false}"#, false),
        (br#"{"version":1,"carrySidecars":"false"}"#, false),
        (br#"{"version":1,"carrySidecars":0}"#, false),
    ] {
        disk.add_file(path, content);
        assert_eq!(carries(&*disk), expected, "{}", String::from_utf8_lossy(content));
    }

    // There but unreadable (locked by an editor, no access).
    disk.add_file(path, br#"{"version":1,"carrySidecars":true}"#);
    disk.fail(FsOp::ReadText, path, io::ErrorKind::PermissionDenied);
    let loaded = MetadataSettingsFile::load(&*disk, path);
    assert!(!loaded.settings.carry_sidecars);
    assert!(!loaded.is_writable());
}

#[test]
fn an_oversized_sidecar_is_refused_and_never_truncated() {
    let mut big = document(1, "0");
    big.resize(MAX_XMP_BYTES + 10, b' ');
    let rig = Rig::with_sidecar(&big);
    let result = rig.write(stars(4));
    assert!(
        matches!(result, Err(SidecarError::Xmp(XmpError::TooLarge))),
        "{result:?}"
    );
    assert_eq!(rig.sidecar().unwrap(), big);
}

#[test]
fn a_backup_that_cannot_take_its_name_stops_the_write() {
    let old = document(1, "0");
    let rig = Rig::with_sidecar(&old);
    let hooks = Arc::new(HookFileSystem::new(rig.disk.clone()));
    hooks.set_move_hook(Some(Arc::new(|_: &Path, to: &Path| {
        to.starts_with(BACKUPS).then(|| io::Error::other("denied"))
    })));
    let result = write(&rig.writer_on(hooks.clone(), MIN_BACKUP_CAP_BYTES), stars(4));
    assert!(matches!(result, Err(SidecarError::Backup(_))), "{result:?}");
    assert_eq!(rig.sidecar().unwrap(), old);
    assert!(rig.backup_contents().is_empty());

    // Another process stored the same content first: that is a backup too.
    let disk = rig.disk.clone();
    let content = old.clone();
    hooks.set_move_hook(Some(Arc::new(move |_: &Path, to: &Path| {
        to.starts_with(BACKUPS).then(|| {
            disk.add_file(to, &content);
            io::Error::other("already there")
        })
    })));
    let result = write(&rig.writer_on(hooks, MIN_BACKUP_CAP_BYTES), stars(4));
    assert_eq!(result.unwrap(), WriteOutcome::Updated);
    assert_eq!(rig.backup_contents(), std::slice::from_ref(&old));
}

#[test]
fn a_backup_lists_every_place_its_content_came_from() {
    let old = document(1, "0");
    let rig = Rig::with_sidecar(&old);
    rig.write(stars(4)).unwrap();
    rig.disk.add_file(r"C:\other\a.cr3", b"raw");
    rig.disk.add_file(r"C:\other\a.xmp", &old);
    let writer = rig.writer();
    let second = |change| {
        writer.write(
            Path::new(r"C:\other\a.cr3"),
            Path::new(r"C:\other\a.xmp"),
            &change,
            &LabelNames::default(),
        )
    };
    second(stars(4)).unwrap();
    let list = rig.backups("path")[0].clone();
    let origins = format!("{SIDECAR}\nC:\\other\\a.xmp\n");
    assert_eq!(rig.disk.file_content(&list).unwrap(), origins.as_bytes());

    // A list that cannot be read is not replaced, and the sidecar is not touched.
    rig.disk.add_file(r"C:\other\a.xmp", &old);
    rig.disk.fail_locked(FsOp::ReadText, &list);
    assert!(matches!(second(stars(5)), Err(SidecarError::Backup(_))));
    rig.disk.clear_faults();
    assert_eq!(rig.disk.file_content(&list).unwrap(), origins.as_bytes());
    assert_eq!(rig.disk.file_content(r"C:\other\a.xmp").unwrap(), old);
}

#[test]
fn the_letter_case_of_an_existing_sidecar_stays() {
    let rig = Rig::new();
    rig.disk.add_file(r"C:\photos\A.XMP", &document(1, "0"));
    rig.write(stars(4)).unwrap();
    assert_eq!(rig.photo_files(), ["A.XMP", "a.cr3"].map(str::to_owned).into());
}

/// Another program saves inside the swap window (`saves[n]` before swap `n`).
fn save_before_swaps(rig: &Rig, saves: Vec<Vec<u8>>) {
    let mut saves = saves.into_iter();
    *rig.replacer.before.lock().unwrap() = Some(Box::new(move |disk: &FakeFileSystem| {
        if let Some(bytes) = saves.next() {
            disk.add_file(SIDECAR, &bytes);
        }
    }));
}

#[test]
fn a_save_that_lands_while_the_other_one_is_put_back_is_backed_up() {
    let rig = Rig::with_sidecar(&document(1, "0"));
    save_before_swaps(&rig, vec![document(2, "+1"), document(3, "+2")]);
    assert_eq!(rig.write(stars(4)).unwrap(), WriteOutcome::Updated);
    assert_eq!(rig.sidecar().unwrap(), document(4, "+2"), "the newest save wins");
    assert!(rig.backup_contents().contains(&document(2, "+1")));
    assert!(rig.backup_contents().contains(&document(3, "+2")));
    assert_eq!(rig.photo_files(), both());
}

#[test]
fn an_oversized_save_during_the_put_back_stays_whole() {
    let rig = Rig::with_sidecar(&document(1, "0"));
    let mut big = document(3, "+2");
    big.resize(MAX_XMP_BYTES + 10, b' ');
    save_before_swaps(&rig, vec![document(2, "+1"), big.clone()]);
    let result = rig.write(stars(4));
    assert!(
        matches!(result, Err(SidecarError::Xmp(XmpError::TooLarge))),
        "{result:?}"
    );
    assert_eq!(rig.sidecar().unwrap(), big);
    assert!(rig.backup_contents().iter().all(|bytes| bytes.len() <= MAX_XMP_BYTES));
    assert_eq!(rig.photo_files(), both());
}

#[test]
fn a_program_that_keeps_saving_during_the_put_back_loses_nothing() {
    let rig = Rig::with_sidecar(&document(1, "0"));
    let saves: Vec<_> = (2..=5).map(|n| document(n, "+1")).collect();
    save_before_swaps(&rig, saves);
    let result = rig.write(stars(4));
    let Err(SidecarError::Stranded { kept, .. }) = result else {
        panic!("{result:?}");
    };
    assert_eq!(rig.disk.file_content(kept).unwrap(), document(5, "+1"));
    assert!(rig.backup_contents().contains(&document(5, "+1")));
}

#[test]
fn a_sidecar_taken_away_before_the_swap_is_not_reported_as_stranded() {
    let rig = Rig::with_sidecar(&document(1, "0"));
    *rig.replacer.before.lock().unwrap() = Some(Box::new(|disk: &FakeFileSystem| {
        disk.delete(Path::new(SIDECAR)).unwrap();
    }));
    let result = rig.write(stars(4));
    assert!(matches!(result, Err(SidecarError::Io(_))), "{result:?}");
    assert_eq!(rig.photo_files(), ["a.cr3".to_owned()].into());
}

#[test]
fn a_backup_that_cannot_be_rewritten_is_kept() {
    let old = document(1, "0");
    let rig = Rig::with_sidecar(&old);
    rig.write(stars(4)).unwrap();
    rig.disk.add_file(SIDECAR, &old);
    let backup = rig.backups("xmp")[0].clone();
    rig.disk.fail_locked(FsOp::Move, &backup);
    assert_eq!(rig.write(stars(5)).unwrap(), WriteOutcome::Updated);
    assert_eq!(rig.backup_contents(), std::slice::from_ref(&old));
    assert!(rig.backups("tmp").is_empty());
}

#[test]
fn a_put_back_that_fails_leaves_the_other_programs_file_in_place() {
    let rig = Rig::with_sidecar(&document(1, "0"));
    save_before_swaps(&rig, vec![document(2, "+1")]);
    *rig.replacer.failure.lock().unwrap() = Failure::Renamed;
    rig.replacer.sound_calls.store(1, Ordering::SeqCst);
    let result = rig.write(stars(4));
    assert!(matches!(result, Err(SidecarError::Io(_))), "{result:?}");
    assert_eq!(rig.sidecar().unwrap(), document(2, "+1"));
    assert_eq!(rig.photo_files(), both());
}

#[test]
fn a_put_back_that_fails_keeps_a_save_newer_than_the_one_put_back() {
    let rig = Rig::with_sidecar(&document(1, "0"));
    save_before_swaps(&rig, vec![document(2, "+1"), document(3, "+2")]);
    *rig.replacer.failure.lock().unwrap() = Failure::Renamed;
    rig.replacer.sound_calls.store(1, Ordering::SeqCst);
    let result = rig.write(stars(4));
    assert!(matches!(result, Err(SidecarError::Io(_))), "{result:?}");
    assert_eq!(rig.sidecar().unwrap(), document(3, "+2"));
    assert_eq!(rig.photo_files(), both());
}

#[test]
fn a_put_back_that_does_nothing_says_where_the_other_file_is() {
    let rig = Rig::with_sidecar(&document(1, "0"));
    save_before_swaps(&rig, vec![document(2, "+1")]);
    *rig.replacer.failure.lock().unwrap() = Failure::Untouched;
    rig.replacer.sound_calls.store(1, Ordering::SeqCst);
    let result = rig.write(stars(4));
    let Err(SidecarError::Stranded { kept, .. }) = result else {
        panic!("{result:?}");
    };
    assert_eq!(rig.disk.file_content(kept).unwrap(), document(2, "+1"));
}

#[test]
fn a_write_says_what_it_replaced_and_an_expected_value_guards_the_next_one() {
    let rig = Rig::with_sidecar(&document(1, "0"));
    let writer = rig.writer();
    let replacing = |change: XmpChange, expected: Option<&XmpChange>| {
        writer.write_replacing(
            Path::new(IMAGE),
            Path::new(SIDECAR),
            &change,
            &LabelNames::default(),
            expected,
        )
    };

    let replaced = |previous: u8, written: u8| Replaced::Value {
        previous: stars(previous),
        written: stars(written),
    };

    assert_eq!(replacing(stars(4), None).unwrap().1, replaced(1, 4));
    assert_eq!(replacing(stars(4), None).unwrap().1, Replaced::Nothing);
    let changed = rig.sidecar().unwrap();
    assert!(matches!(
        replacing(stars(1), Some(&stars(5))),
        Err(SidecarError::NotExpected)
    ));
    assert_eq!(rig.sidecar().unwrap(), changed);
    assert_eq!(replacing(stars(1), Some(&stars(4))).unwrap().1, replaced(4, 1));

    rig.disk.add_file(SIDECAR, &document(9, "0"));
    assert_eq!(replacing(stars(2), None).unwrap().1, Replaced::Unknown);

    rig.disk.delete(Path::new(SIDECAR)).unwrap();
    assert!(matches!(
        replacing(stars(1), Some(&stars(2))),
        Err(SidecarError::NotExpected)
    ));
    assert!(rig.sidecar().is_none());
}

#[test]
fn a_replaced_label_comes_back_as_its_old_text_after_the_names_change() {
    let rig = Rig::with_sidecar(&document(1, "0"));
    let writer = rig.writer();
    let replacing = |change: &XmpChange, names: &LabelNames, expected: Option<&XmpChange>| {
        writer
            .write_replacing(Path::new(IMAGE), Path::new(SIDECAR), change, names, expected)
            .unwrap()
            .1
    };
    let english = LabelNames::default();
    let renamed = LabelNames {
        red: "Rouge".to_owned(),
        ..LabelNames::default()
    };
    replacing(&XmpChange::Label(Some(Label::Red)), &english, None);
    let Replaced::Value { previous, .. } = replacing(&XmpChange::Label(None), &english, None) else {
        panic!("the removed label is not reported");
    };

    replacing(&previous, &renamed, Some(&XmpChange::Label(None)));

    let names = read(&rig.sidecar().unwrap(), &english).unwrap();
    assert_eq!(names.label, Some(Label::Red), "the text is 'Red' again");
}

#[test]
fn a_written_label_is_still_expected_after_the_names_change() {
    let rig = Rig::with_sidecar(&document(1, "0"));
    let writer = rig.writer();
    let replacing = |change: &XmpChange, names: &LabelNames, expected: Option<&XmpChange>| {
        writer
            .write_replacing(Path::new(IMAGE), Path::new(SIDECAR), change, names, expected)
            .unwrap()
            .1
    };
    let english = LabelNames::default();
    let renamed = LabelNames {
        red: "Rouge".to_owned(),
        ..LabelNames::default()
    };
    let red = XmpChange::Label(Some(Label::Red));
    let Replaced::Value { previous, written } = replacing(&red, &english, None) else {
        panic!("the new label is not reported");
    };
    assert_eq!(written, XmpChange::Label(Some(Label::Custom("Red".to_owned()))));

    replacing(&previous, &renamed, Some(&written));

    assert_eq!(read(&rig.sidecar().unwrap(), &english).unwrap().label, None);
}

// ---- when the backup folder is listed ---------------------------------------------------------------------------------------

/// A disk that counts how often the backup folder is listed, and can refuse to list it.
struct Listed {
    rig: Rig,
    hooks: Arc<HookFileSystem>,
    listings: Arc<AtomicUsize>,
    broken: Arc<AtomicBool>,
}

impl Listed {
    fn new() -> Self {
        let rig = Rig::new();
        let hooks = Arc::new(HookFileSystem::new(rig.disk.clone()));
        let listings = Arc::new(AtomicUsize::new(0));
        let broken = Arc::new(AtomicBool::new(false));
        let (count, fail) = (listings.clone(), broken.clone());
        hooks.set_enumerate_files_hook(Some(Arc::new(move |directory: &Path| {
            if directory != Path::new(BACKUPS) {
                return None;
            }
            count.fetch_add(1, Ordering::SeqCst);
            fail.load(Ordering::SeqCst).then(|| io::Error::other("listing refused"))
        })));
        Self {
            rig,
            hooks,
            listings,
            broken,
        }
    }

    fn store(&self, cap: u64) -> BackupStore {
        BackupStore::new(self.hooks.clone(), PathBuf::from(BACKUPS), cap)
    }

    /// Saves 100 bytes that differ for every `n`.
    fn save(&self, store: &BackupStore, n: usize) -> PathBuf {
        let bytes = format!("{n:0100}").into_bytes();
        store
            .save(self.rig.replacer.as_ref(), Path::new(SIDECAR), &bytes)
            .unwrap()
    }

    fn listings(&self) -> usize {
        self.listings.load(Ordering::SeqCst)
    }
}

#[test]
fn a_store_without_usage_lists_at_every_save() {
    let listed = Listed::new();
    let store = listed.store(10_000);
    for n in 1..=3 {
        listed.save(&store, n);
        assert_eq!(listed.listings(), n);
    }
}

#[test]
fn a_store_with_usage_lists_at_the_first_save_and_again_after_64_more() {
    let listed = Listed::new();
    let store = listed.store(MIN_BACKUP_CAP_BYTES).with_usage(Arc::default());
    for n in 1..=64 {
        listed.save(&store, n);
        assert_eq!(listed.listings(), 1, "save {n}");
    }
    listed.save(&store, 65);
    assert_eq!(listed.listings(), 2);
}

#[test]
fn crossing_the_cap_lists_at_once_and_leaves_room_below_it() {
    let listed = Listed::new();
    let store = listed.store(1_000).with_usage(Arc::default());
    for n in 1..=10 {
        listed.save(&store, n);
    }
    assert_eq!((listed.listings(), listed.rig.backups("xmp").len()), (1, 10));

    let newest = listed.save(&store, 11);

    assert_eq!(listed.listings(), 2);
    assert_eq!(listed.rig.backups("xmp").len(), 9, "900 bytes: not above 950");
    assert!(listed.rig.disk.file_exists(&newest));
    listed.save(&store, 12);
    assert_eq!(listed.listings(), 2, "the room left needs no listing");
}

#[test]
fn a_cap_below_one_backup_keeps_the_new_one_with_usage() {
    let listed = Listed::new();
    let store = listed.store(1).with_usage(Arc::default());
    let first = listed.save(&store, 1);
    assert_eq!(listed.rig.backups("xmp"), [first]);

    let second = listed.save(&store, 2);

    assert_eq!(listed.rig.backups("xmp"), [second]);
    assert_eq!(listed.listings(), 2);
}

#[test]
fn a_failed_listing_makes_the_next_save_list_again() {
    let listed = Listed::new();
    let store = listed.store(10_000).with_usage(Arc::default());
    listed.broken.store(true, Ordering::SeqCst);
    let first = listed.save(&store, 1);
    assert!(listed.rig.disk.file_exists(&first));
    assert_eq!(listed.listings(), 1);

    listed.broken.store(false, Ordering::SeqCst);
    listed.save(&store, 2);
    assert_eq!(listed.listings(), 2);
    listed.save(&store, 3);
    assert_eq!(listed.listings(), 2);
}

#[test]
fn a_lowered_cap_is_applied_at_the_next_save() {
    let listed = Listed::new();
    let usage = Arc::new(BackupUsage::default());
    let wide = listed.store(10_000).with_usage(usage.clone());
    for n in 1..=3 {
        listed.save(&wide, n);
    }

    let newest = listed.save(&listed.store(150).with_usage(usage), 4);

    assert_eq!(listed.listings(), 2);
    assert_eq!(listed.rig.backups("xmp"), [newest]);
}

#[test]
fn backups_of_another_process_are_seen_after_64_saves() {
    let listed = Listed::new();
    let store = listed.store(10_000).with_usage(Arc::default());
    listed.save(&store, 1);
    let foreign = format!(r"{BACKUPS}\foreign.xmp");
    listed
        .rig
        .disk
        .add_file_at(&foreign, &[b' '; 20_000], DateTimeUtc::from_ticks(1_000).unwrap());
    for n in 2..=64 {
        listed.save(&store, n);
    }
    assert!(listed.rig.disk.file_exists(Path::new(&foreign)));

    listed.save(&store, 65);

    assert!(!listed.rig.disk.file_exists(Path::new(&foreign)));
    assert_eq!(listed.rig.backups("xmp").len(), 65);
    assert_eq!(listed.listings(), 2);
}

// Failures of the develop-settings write (`write_settings`), which goes the same way as a rating but has its own checks.

fn settings_block() -> SettingsBlock {
    SettingsBlock::of(&ToneSettings {
        exposure: 50,
        ..ToneSettings::default()
    })
    .expect("something to write")
}

fn write_settings(writer: &SidecarWriter) -> Result<WriteOutcome, SidecarError> {
    writer
        .write_settings(
            Path::new(IMAGE),
            Path::new(SIDECAR),
            Some(&settings_block()),
            SettingsExpected::Anything,
            &LabelNames::default(),
            &XmpMetadata::default(),
        )
        .map(|write| write.outcome)
}

/// A sidecar with a rating and no develop settings: ones of another program would be refused.
fn rated_document(stars_of_other: u8) -> Vec<u8> {
    let rig = Rig::new();
    rig.write(stars(stars_of_other)).expect("rated");
    rig.sidecar().expect("sidecar")
}

/// Another program saves a two-star sidecar just before the check of each of the first `times` attempts.
fn rated_before_check(rig: &Rig, times: usize) -> Arc<HookFileSystem> {
    let hooks = Arc::new(HookFileSystem::new(rig.disk.clone()));
    let disk = rig.disk.clone();
    let reads = AtomicUsize::new(0);
    let other = rated_document(2);
    hooks.set_open_read_hook(Some(Arc::new(move |path: &Path| {
        if path == Path::new(SIDECAR) {
            let n = reads.fetch_add(1, Ordering::SeqCst) + 1;
            // Reads come in pairs (first read, check): the check of attempt k is read 2k. Each save differs.
            if n % 2 == 0 && n / 2 <= times {
                let mut bytes = other.clone();
                bytes.extend(std::iter::repeat_n(b'\n', n));
                disk.add_file(SIDECAR, &bytes);
            }
        }
        None
    })));
    hooks
}

fn has_our_settings(bytes: &[u8]) -> bool {
    settings_state(bytes) == Ok(SettingsState::Ours(settings_block()))
}

#[test]
fn settings_never_go_into_a_read_only_sidecar() {
    let old = rated_document(1);
    let rig = Rig::with_sidecar(&old);
    rig.replacer.read_only.store(true, Ordering::SeqCst);

    let result = write_settings(&rig.writer());

    assert!(matches!(result, Err(SidecarError::ReadOnly)), "{result:?}");
    assert_eq!(rig.sidecar().unwrap(), old);
    assert_eq!(rig.photo_files(), both());
    assert_eq!(rig.backup_contents(), Vec::<Vec<u8>>::new());
}

#[test]
fn settings_are_written_over_a_change_made_between_the_read_and_the_swap() {
    let rig = Rig::with_sidecar(&rated_document(1));
    let hooks = rated_before_check(&rig, 1);

    let result = write_settings(&rig.writer_on(hooks, MIN_BACKUP_CAP_BYTES));

    assert!(matches!(result, Ok(WriteOutcome::Updated)), "{result:?}");
    let now = rig.sidecar().unwrap();
    assert!(has_our_settings(&now));
    // The other program's rating, not the one first read.
    assert_eq!(rating(&now), 2);
    assert_eq!(rig.photo_files(), both());
}

#[test]
fn settings_leave_a_sidecar_that_keeps_changing_alone() {
    let rig = Rig::with_sidecar(&rated_document(1));
    let hooks = rated_before_check(&rig, 9);

    let result = write_settings(&rig.writer_on(hooks, MIN_BACKUP_CAP_BYTES));

    assert!(matches!(result, Err(SidecarError::Changed)), "{result:?}");
    assert!(!has_our_settings(&rig.sidecar().unwrap()));
    assert_eq!(rig.photo_files(), both());
}

#[test]
fn settings_on_a_full_disk_change_nothing_and_leave_no_temp_file() {
    let old = rated_document(1);
    for existing in [true, false] {
        let rig = if existing { Rig::with_sidecar(&old) } else { Rig::new() };
        let faults = Arc::new(HookFileSystem::new(rig.disk.clone()));
        faults.set_open_append_hook(Some(Arc::new(|path: &Path| {
            (!path.starts_with(BACKUPS)).then(|| io::Error::from(io::ErrorKind::StorageFull))
        })));

        let result = write_settings(&rig.writer_on(faults, MIN_BACKUP_CAP_BYTES));

        assert!(
            matches!(&result, Err(SidecarError::Io(error)) if error.kind() == io::ErrorKind::StorageFull),
            "{existing}: {result:?}"
        );
        assert_eq!(rig.sidecar(), existing.then(|| old.clone()));
        assert!(rig.photo_files().iter().all(|name| name == "a.cr3" || name == "a.xmp"));
    }
}

#[test]
fn settings_whose_swap_fails_keep_the_old_file_and_no_temp_file() {
    let old = rated_document(1);
    for failure in [Failure::Untouched, Failure::Renamed] {
        let rig = Rig::with_sidecar(&old);
        *rig.replacer.failure.lock().unwrap() = failure;

        let result = write_settings(&rig.writer());

        assert!(matches!(result, Err(SidecarError::Io(_))), "{result:?}");
        assert_eq!(rig.sidecar().unwrap(), old);
        assert_eq!(rig.photo_files(), both());
    }
}

// Rust-only: the auto-advance switch is written once it was used, and off by default.
#[test]
fn the_auto_advance_switch_is_off_by_default_and_kept_once_used() {
    let disk = FakeFileSystem::new();
    disk.add_dir(r"C:\data");
    let path = Path::new(r"C:\data\metadata.json");
    let mut loaded = MetadataSettingsFile::load(&disk, path);
    assert!(!loaded.settings.auto_advance);
    loaded.save(&disk, path).unwrap();
    let text = String::from_utf8(disk.file_content(path).unwrap()).unwrap();
    assert!(!text.contains("autoAdvance"), "{text}");

    loaded.settings.auto_advance = true;
    loaded.save(&disk, path).unwrap();
    let mut kept = MetadataSettingsFile::load(&disk, path);
    assert!(kept.settings.auto_advance);

    kept.settings.auto_advance = false;
    kept.save(&disk, path).unwrap();
    assert!(!MetadataSettingsFile::load(&disk, path).settings.auto_advance);
}
