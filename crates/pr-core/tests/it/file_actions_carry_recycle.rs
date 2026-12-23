//! Delete carries the `.xmp`/`.acr` sidecars, Undo of such a Delete, and what reconcile and the Recovery retry make of a
//! one-photo manifest line (`docs/LIGHTROOM-PLAN.md` R4b, Rust-only: no C# test to port). Everything runs on a
//! [`FakeFileSystem`] and a [`FakeRecycleBin`]: no real Recycle Bin is ever touched (AGENTS.md).

use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use pr_core::abstractions::{Clock, FileSystem, RecycleBin};
use pr_core::app_paths::AppPaths;
use pr_core::catalog::types::CaptureGroup;
use pr_core::file_actions::journal::{OperationJournal, OperationJournalOptions};
use pr_core::file_actions::journal_line::JournalEntry;
use pr_core::file_actions::recovery_check::{RecoveryFileCheck, RecoveryVerdict};
use pr_core::file_actions::recovery_retry::{EnglishRecoveryRetryTexts, RecoveryRetryResult, RecoveryRetryService};
use pr_core::file_actions::service::FileActionService;
use pr_core::file_actions::types::{CaptureGroupActionRequest, FileActionRequest, FileActionResult};
use pr_core::file_actions::undo::{EnglishUndoTexts, MoveOverride, UndoService};
use pr_core::model::{FileOperationType, JournalState};
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_test_support::{FakeClock, FakeFileSystem, FakeRecycleBin, FsOp, HookFileSystem};

const RAW: &str = r"C:\shots\IMG_1.cr2";
const XMP: &str = r"C:\shots\IMG_1.xmp";
const ACR: &str = r"C:\shots\IMG_1.acr";
const QUALIFIED: &str = r"C:\shots\IMG_1.cr2.xmp";
/// Manifest order of [`Env::raw_with_sidecars`].
const ALL_FOUR: [&str; 4] = [RAW, XMP, ACR, QUALIFIED];

struct Env {
    disk: Arc<FakeFileSystem>,
    bin: Arc<FakeRecycleBin>,
    journal: Arc<OperationJournal>,
}

impl Env {
    fn new() -> Self {
        let disk = Arc::new(FakeFileSystem::new());
        disk.add_dir(r"C:\shots");
        let bin = Arc::new(FakeRecycleBin::new(disk.clone()));
        let journal = Self::open_journal(&disk, &bin);
        Self { disk, bin, journal }
    }

    /// A journal over the same files, as the next start of the app opens it.
    fn open_journal(disk: &Arc<FakeFileSystem>, bin: &Arc<FakeRecycleBin>) -> Arc<OperationJournal> {
        let paths = AppPaths::new(Path::new(r"C:\data"), None, false);
        let fs: Arc<dyn FileSystem> = disk.clone();
        let recycle_bin: Arc<dyn RecycleBin> = bin.clone();
        Arc::new(OperationJournal::with_options(
            &paths,
            fs,
            Arc::new(FakeClock::new()),
            OperationJournalOptions {
                recycle_bin: Some(recycle_bin),
                ..OperationJournalOptions::default()
            },
        ))
    }

    fn add(&self, path: &str, content: &str) {
        self.disk.add_file(path, content.as_bytes());
    }

    fn raw_with_sidecars(&self) {
        self.add(RAW, "raw");
        self.add(XMP, "rating 1");
        self.add(ACR, "develop");
        self.add(QUALIFIED, "qualified");
    }

    fn exists(&self, path: &str) -> bool {
        self.disk.file_exists(Path::new(path))
    }

    fn plain_service(&self) -> FileActionService {
        self.service_with_bin(self.bin.clone())
    }

    fn service_with_bin(&self, bin: Arc<dyn RecycleBin>) -> FileActionService {
        FileActionService::new(self.journal.clone(), self.disk.clone(), Arc::new(FakeClock::new()), bin)
    }

    fn service(&self) -> FileActionService {
        self.plain_service().with_carry_sidecars(Arc::new(|| true))
    }

    fn delete(&self, service: &FileActionService, source: &str) -> FileActionResult {
        service.execute(
            &FileActionRequest::new(source, FileOperationType::Recycle),
            &CancelToken::none(),
        )
    }

    fn undo(&self) -> UndoService {
        UndoService::new(
            self.journal.clone(),
            self.disk.clone(),
            self.bin.clone(),
            Arc::new(EnglishUndoTexts),
        )
    }

    fn entries(&self) -> Vec<JournalEntry> {
        let mut entries = Vec::new();
        self.journal
            .read_entries(&mut |entry| entries.push(entry))
            .expect("read journal");
        entries
    }

    fn last_entry(&self) -> JournalEntry {
        self.entries().pop().expect("a journal line")
    }

    fn binned(&self) -> Vec<PathBuf> {
        self.bin.binned_paths()
    }
}

fn paths(list: &[&str]) -> Vec<PathBuf> {
    list.iter().map(PathBuf::from).collect()
}

fn manifest(entry: &JournalEntry) -> Vec<&str> {
    entry
        .group_members
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|member| member.source.as_str())
        .collect()
}

/// A send hook that fails for `path` only.
fn refuse(env: &Env, path: &'static str) {
    env.bin.set_send_hook(Some(Arc::new(move |sent: &Path| {
        (sent == Path::new(path)).then(|| io::Error::other("in use"))
    })));
}

// Delete of one photo

#[test]
fn delete_with_carrying_recycles_every_sidecar_as_one_manifest_line() {
    let env = Env::new();
    env.raw_with_sidecars();

    let result = env.delete(&env.service(), RAW);

    assert!(result.succeeded, "{:?}", result.error);
    assert_eq!(result.destination_path, None);
    assert_eq!(result.size, 3);
    assert!(!result.permanently_deleted);
    assert_eq!(env.binned(), paths(&ALL_FOUR));
    let report = result.companions.expect("report");
    assert_eq!(report.members.len(), 4);
    assert!(report.not_recycled.is_empty() && report.recycle_unconfirmed.is_empty());

    let entries = env.entries();
    assert_eq!(
        entries.iter().map(|e| e.state).collect::<Vec<_>>(),
        [JournalState::Prepared, JournalState::Committed]
    );
    for entry in &entries {
        assert_eq!(entry.op_type, FileOperationType::Recycle);
        assert_eq!(manifest(entry), ALL_FOUR);
        assert_eq!((entry.source.as_str(), entry.destination.as_deref()), (RAW, None));
        assert_eq!((entry.permanent, entry.size), (None, 3));
        assert!(entry.group_id.is_some());
    }
}

#[test]
fn delete_with_carrying_off_recycles_the_photo_alone_with_a_plain_line() {
    for service_of in [
        |env: &Env| env.plain_service(),
        |env: &Env| env.plain_service().with_carry_sidecars(Arc::new(|| false)),
    ] {
        let env = Env::new();
        env.raw_with_sidecars();

        let result = env.delete(&service_of(&env), RAW);

        assert!(result.succeeded, "{:?}", result.error);
        assert!(result.companions.is_none());
        assert_eq!(env.binned(), paths(&[RAW]));
        for entry in env.entries() {
            assert_eq!((entry.group_id, entry.group_members), (None, None));
        }
    }
}

#[test]
fn delete_leaves_a_shared_sidecar_and_a_jpeg_never_takes_the_raws() {
    for (photo, other) in [(RAW, r"C:\shots\IMG_1.dng"), (r"C:\shots\IMG_1.jpg", RAW)] {
        let env = Env::new();
        env.add(photo, "photo");
        env.add(other, "other");
        env.add(XMP, "rating");

        let result = env.delete(&env.service(), photo);

        assert!(result.succeeded, "{photo}: {:?}", result.error);
        assert_eq!(env.binned(), paths(&[photo]));
        assert!(env.exists(XMP), "{photo}");
        let left = result.companions.map(|report| report.left_behind).unwrap_or_default();
        assert_eq!(left, if photo == RAW { vec![XMP.to_owned()] } else { Vec::new() });
        assert!(env.entries()[0].group_members.is_none());
    }
}

#[test]
fn delete_goes_on_when_a_sidecar_cannot_be_recycled_and_the_committed_line_leaves_it_out() {
    let env = Env::new();
    env.raw_with_sidecars();
    refuse(&env, XMP);

    let result = env.delete(&env.service(), RAW);

    assert!(result.succeeded, "{:?}", result.error);
    assert_eq!(env.binned(), paths(&[RAW, ACR, QUALIFIED]));
    assert!(env.exists(XMP));
    let report = result.companions.expect("report");
    assert_eq!(report.not_recycled, [XMP]);
    assert!(report.recycle_unconfirmed.is_empty());
    assert_eq!(report.members.len(), 3);
    let entries = env.entries();
    assert_eq!(manifest(&entries[0]), ALL_FOUR, "what was intended");
    assert_eq!(entries[1].state, JournalState::Committed);
    assert_eq!(manifest(&entries[1]), [RAW, ACR, QUALIFIED], "what went");
}

#[test]
fn delete_reports_a_sidecar_that_is_gone_although_the_bin_failed() {
    let env = Env::new();
    env.raw_with_sidecars();
    let disk = env.disk.clone();
    env.bin.set_send_hook(Some(Arc::new(move |sent: &Path| {
        (sent == Path::new(ACR)).then(|| {
            disk.delete(sent).expect("delete");
            io::Error::other("deleted permanently")
        })
    })));

    let result = env.delete(&env.service(), RAW);

    assert!(result.succeeded, "{:?}", result.error);
    let report = result.companions.expect("report");
    assert_eq!(report.recycle_unconfirmed, [ACR]);
    assert!(report.not_recycled.is_empty());
    assert_eq!(manifest(&env.last_entry()), ALL_FOUR, "the journal remembers it");
}

#[test]
fn delete_leaves_a_sidecar_that_changed_after_the_check() {
    let env = Env::new();
    env.raw_with_sidecars();
    let disk = env.disk.clone();
    env.bin.set_send_hook(Some(Arc::new(move |sent: &Path| {
        if sent == Path::new(RAW) {
            disk.add_file(XMP, b"written by another program");
        }
        None
    })));

    let result = env.delete(&env.service(), RAW);

    assert!(result.succeeded, "{:?}", result.error);
    assert!(env.exists(XMP));
    assert_eq!(result.companions.expect("report").not_recycled, [XMP]);
}

/// A bin that reports success for `keeps` and leaves the file where it is.
struct SilentBin {
    inner: Arc<FakeRecycleBin>,
    keeps: PathBuf,
}

impl RecycleBin for SilentBin {
    fn send_to_recycle_bin(&self, path: &Path) -> io::Result<()> {
        if path == self.keeps {
            return Ok(());
        }
        self.inner.send_to_recycle_bin(path)
    }

    fn try_restore(&self, path: &Path, size: u64, written: DateTimeUtc) -> io::Result<bool> {
        self.inner.try_restore(path, size, written)
    }
}

#[test]
fn delete_does_not_believe_a_bin_that_left_the_sidecar_in_place() {
    let env = Env::new();
    env.raw_with_sidecars();
    let bin = Arc::new(SilentBin {
        inner: env.bin.clone(),
        keeps: PathBuf::from(XMP),
    });
    let service = env.service_with_bin(bin).with_carry_sidecars(Arc::new(|| true));

    let result = env.delete(&service, RAW);

    assert!(result.succeeded, "{:?}", result.error);
    assert_eq!(result.companions.expect("report").not_recycled, [XMP]);
    assert_eq!(manifest(&env.last_entry()), [RAW, ACR, QUALIFIED]);
}

#[test]
fn delete_takes_only_the_sidecars_the_bin_can_hold_together_with_the_photo() {
    // Sizes: photo 3, xmp 8, acr 7, qualified 9.
    for (capacity, taken) in [
        (3, vec![RAW]),
        (11, vec![RAW, XMP]),
        (10, vec![RAW, ACR]),
        (18, vec![RAW, XMP, ACR]),
    ] {
        let env = Env::new();
        env.raw_with_sidecars();
        env.bin.set_capacity(Some(capacity));

        let result = env.delete(&env.service(), RAW);

        assert!(result.succeeded, "{capacity}: {:?}", result.error);
        assert_eq!(env.binned(), paths(&taken), "{capacity}");
        let report = result.companions.expect("report");
        assert_eq!(report.not_recycled.len(), 4 - taken.len(), "{capacity}");
        assert!(report.not_recycled.iter().all(|path| env.exists(path)));
        let line = env.last_entry();
        if taken.len() == 1 {
            assert!(line.group_members.is_none(), "a plain line");
        } else {
            assert_eq!(manifest(&line), taken, "{capacity}");
        }
    }
}

#[test]
fn delete_permanently_never_deletes_a_sidecar() {
    let env = Env::new();
    env.raw_with_sidecars();
    env.bin.set_can_recycle(false);
    let mut request = FileActionRequest::new(RAW, FileOperationType::Recycle);
    request.allow_permanent_delete = true;

    let result = env.service().execute(&request, &CancelToken::none());

    assert!(result.succeeded, "{:?}", result.error);
    assert!(result.permanently_deleted);
    assert_eq!(env.bin.permanently_deleted(), paths(&[RAW]));
    assert!(env.exists(XMP) && env.exists(ACR) && env.exists(QUALIFIED));
    assert_eq!(result.companions.expect("report").not_recycled, [XMP, ACR, QUALIFIED]);
    let line = env.last_entry();
    assert!(line.group_members.is_none());
    assert_eq!(line.permanent, Some(true));
}

#[test]
fn delete_that_fails_on_the_photo_touches_no_sidecar() {
    let env = Env::new();
    env.raw_with_sidecars();
    refuse(&env, RAW);

    let result = env.delete(&env.service(), RAW);

    assert!(!result.succeeded);
    assert!(!result.source_removed);
    assert!(!result.rollback_incomplete);
    assert!(env.binned().is_empty());
    assert_eq!(result.error.as_deref(), Some("in use"));
    let line = env.last_entry();
    assert_eq!(line.state, JournalState::Failed);
    assert_eq!(manifest(&line), ALL_FOUR);
}

#[test]
fn delete_whose_photo_is_gone_after_an_error_names_the_sidecars_left_behind() {
    let env = Env::new();
    env.raw_with_sidecars();
    let disk = env.disk.clone();
    env.bin.set_send_hook(Some(Arc::new(move |sent: &Path| {
        disk.delete(sent).expect("delete");
        Some(io::Error::other("deleted permanently"))
    })));

    let result = env.delete(&env.service(), RAW);

    assert!(!result.succeeded);
    assert!(result.source_removed);
    assert!(result.rollback_incomplete);
    assert!(env.exists(XMP) && env.exists(ACR) && env.exists(QUALIFIED));
    let error = result.error.expect("message");
    assert!(
        error.contains("Still in the source folder: IMG_1.xmp, IMG_1.acr, IMG_1.cr2.xmp."),
        "{error}"
    );
    assert!(!error.contains("destination folder"), "{error}");
}

#[test]
fn delete_cancelled_after_the_photo_leaves_the_sidecars_and_succeeds() {
    let env = Env::new();
    env.raw_with_sidecars();
    let cancel = CancelToken::new();
    let armed = cancel.clone();
    env.bin.set_send_hook(Some(Arc::new(move |_: &Path| {
        armed.cancel();
        None
    })));

    let result = env
        .service()
        .execute(&FileActionRequest::new(RAW, FileOperationType::Recycle), &cancel);

    assert!(result.succeeded, "{:?}", result.error);
    assert_eq!(env.binned(), paths(&[RAW]));
    assert_eq!(result.companions.expect("report").not_recycled, [XMP, ACR, QUALIFIED]);
    assert_eq!(manifest(&env.last_entry()), [RAW]);
}

#[test]
fn delete_stops_before_anything_when_the_folder_cannot_be_listed() {
    let env = Env::new();
    env.raw_with_sidecars();
    env.disk
        .fail(FsOp::EnumerateFiles, r"C:\shots", io::ErrorKind::PermissionDenied);

    let result = env.delete(&env.service(), RAW);

    assert!(!result.succeeded);
    assert!(env.binned().is_empty());
    assert!(env.entries().is_empty());
}

#[test]
fn delete_keeps_a_sidecar_that_cannot_be_inspected() {
    let env = Env::new();
    env.raw_with_sidecars();
    env.disk.fail(FsOp::Stat, XMP, io::ErrorKind::PermissionDenied);

    let result = env.delete(&env.service(), RAW);

    assert!(result.succeeded, "{:?}", result.error);
    assert_eq!(env.binned(), paths(&[RAW, ACR, QUALIFIED]));
    assert_eq!(result.companions.expect("report").not_recycled, [XMP]);
}

// Capture groups

const JPG: &str = r"C:\shots\IMG_1.jpg";
const JPG_XMP: &str = r"C:\shots\IMG_1.jpg.xmp";

fn capture(env: &Env) {
    env.add(JPG, "jpg");
    env.add(RAW, "raw");
    env.add(XMP, "rating 1");
    env.add(ACR, "develop");
    env.add(JPG_XMP, "jpg's own");
}

fn delete_group() -> CaptureGroupActionRequest {
    let group = CaptureGroup::new(JPG, RAW, Some(XMP.to_owned())).expect("group");
    CaptureGroupActionRequest::new(group, FileOperationType::Recycle)
}

#[test]
fn group_delete_takes_the_sidecars_the_group_does_not_list_only_with_carrying_on() {
    for carrying in [true, false] {
        let env = Env::new();
        capture(&env);
        let service = if carrying { env.service() } else { env.plain_service() };

        let result = service.execute_group(&delete_group(), &CancelToken::none());

        assert!(result.succeeded, "{:?}", result.error);
        assert_eq!(result.companions.is_some(), carrying);
        let mut taken = vec![JPG, RAW, XMP];
        if carrying {
            taken.extend([JPG_XMP, ACR]);
        }
        assert_eq!(env.binned(), paths(&taken));
        assert_eq!(manifest(&env.last_entry()), taken);
        assert_eq!(result.members.len(), taken.len());
    }
}

#[test]
fn group_delete_keeps_a_listed_sidecar_shared_with_a_raw_outside_the_group() {
    for other in [r"C:\shots\IMG_1.dng", r"C:\shots\IMG_1.pef"] {
        for carrying in [true, false] {
            let env = Env::new();
            capture(&env);
            env.add(other, "a second raw");
            let service = if carrying { env.service() } else { env.plain_service() };

            let result = service.execute_group(&delete_group(), &CancelToken::none());

            assert!(result.succeeded, "{:?}", result.error);
            assert_eq!(env.binned().contains(&PathBuf::from(XMP)), !carrying, "{other}");
            assert_eq!(env.exists(XMP), carrying, "{other}");
            if carrying {
                assert_eq!(result.companions.expect("report").left_behind, [XMP, ACR]);
                for entry in env.entries() {
                    assert!(!manifest(&entry).contains(&XMP));
                }
            }
        }
    }
}

#[test]
fn group_delete_goes_on_without_a_sidecar_that_fails_only_with_carrying_on() {
    for carrying in [true, false] {
        let env = Env::new();
        capture(&env);
        refuse(&env, XMP);
        let service = if carrying { env.service() } else { env.plain_service() };

        let result = service.execute_group(&delete_group(), &CancelToken::none());

        assert_eq!(result.succeeded, carrying, "{:?}", result.error);
        assert!(env.exists(XMP));
        if carrying {
            assert_eq!(env.binned(), paths(&[JPG, RAW, JPG_XMP, ACR]));
            assert_eq!(result.companions.expect("report").not_recycled, [XMP]);
            assert_eq!(manifest(&env.last_entry()), [JPG, RAW, JPG_XMP, ACR]);
            assert_eq!(env.last_entry().permanent, None);
            assert_eq!(result.members.len(), 4);
        } else {
            assert_eq!(env.last_entry().state, JournalState::Failed);
            assert_eq!(manifest(&env.last_entry()), [JPG, RAW, XMP]);
        }
    }
}

#[test]
fn group_delete_fails_when_a_photo_fails_even_with_carrying_on() {
    let env = Env::new();
    capture(&env);
    refuse(&env, RAW);

    let result = env.service().execute_group(&delete_group(), &CancelToken::none());

    assert!(!result.succeeded);
    assert!(!result.rollback_incomplete, "a Delete is never rolled back");
    assert_eq!(result.error.as_deref(), Some("in use"));
    assert_eq!(env.binned(), paths(&[JPG]));
}

#[test]
fn group_delete_leaves_the_sidecars_the_bin_cannot_hold_with_the_photos() {
    // jpg 3 + raw 3; the xmp (8) does not fit, the acr (7) behind it does not either, the capacity of 14 takes the xmp.
    for (capacity, carrying, expected) in [
        (6, true, Some(vec![JPG, RAW])),
        (14, true, Some(vec![JPG, RAW, XMP])),
        (6, false, None),
        (5, true, None),
    ] {
        let env = Env::new();
        capture(&env);
        env.bin.set_capacity(Some(capacity));
        let service = if carrying { env.service() } else { env.plain_service() };

        let result = service.execute_group(&delete_group(), &CancelToken::none());

        match expected {
            Some(taken) => {
                assert!(result.succeeded, "{capacity}: {:?}", result.error);
                assert_eq!(env.binned(), paths(&taken), "{capacity}");
                assert_eq!(result.companions.expect("report").not_recycled.len(), 5 - taken.len());
            }
            None => {
                assert!(!result.succeeded, "{capacity} {carrying}");
                assert!(env.binned().is_empty());
                assert!(env.entries().is_empty());
            }
        }
    }
}

#[test]
fn group_delete_permanently_never_takes_an_unlisted_sidecar() {
    let env = Env::new();
    capture(&env);
    env.bin.set_can_recycle(false);
    let mut request = delete_group();
    request.allow_permanent_delete = true;

    let result = env.service().execute_group(&request, &CancelToken::none());

    assert!(result.succeeded, "{:?}", result.error);
    assert!(result.permanently_deleted);
    // The listed sidecar was part of the confirmed capture; the others stay.
    assert_eq!(env.bin.permanently_deleted(), paths(&[JPG, RAW, XMP]));
    assert!(env.exists(ACR) && env.exists(JPG_XMP));
    assert_eq!(result.companions.expect("report").not_recycled, [JPG_XMP, ACR]);
    assert_eq!(env.last_entry().permanent, Some(true));
    // A sidecar without a bin is never part of the plan.
    assert_eq!(manifest(&env.entries()[0]), [JPG, RAW, XMP]);
}

#[test]
fn group_delete_keeps_a_listed_sidecar_that_cannot_be_inspected() {
    let env = Env::new();
    capture(&env);
    env.disk.fail(FsOp::Stat, XMP, io::ErrorKind::PermissionDenied);

    let result = env.service().execute_group(&delete_group(), &CancelToken::none());

    assert!(result.succeeded, "{:?}", result.error);
    assert_eq!(env.binned(), paths(&[JPG, RAW, JPG_XMP, ACR]));
    assert_eq!(result.companions.expect("report").not_recycled, [XMP]);
}

#[test]
fn group_delete_permanently_with_a_sidecar_that_fails_still_journals_a_permanent_delete() {
    let env = Env::new();
    capture(&env);
    env.bin.set_can_recycle(false);
    env.bin.set_delete_permanently_hook(Some(Arc::new(|path: &Path| {
        (path == Path::new(XMP)).then(|| io::Error::other("in use"))
    })));
    let mut request = delete_group();
    request.allow_permanent_delete = true;

    let result = env.service().execute_group(&request, &CancelToken::none());

    assert!(result.succeeded, "{:?}", result.error);
    let line = env.last_entry();
    assert_eq!((line.state, line.permanent), (JournalState::Committed, Some(true)));
    assert_eq!(manifest(&line), [JPG, RAW]);
    let report = result.companions.expect("report");
    assert_eq!(report.not_recycled, [JPG_XMP, ACR, XMP]);
    assert!(report.recycle_unconfirmed.is_empty());
}

#[test]
fn group_delete_stops_when_a_file_that_is_not_a_carried_sidecar_cannot_be_inspected() {
    // A photo with carrying on, and the listed sidecar with carrying off.
    for (carrying, unreadable) in [(true, JPG), (false, XMP)] {
        let env = Env::new();
        capture(&env);
        env.disk.fail(FsOp::Stat, unreadable, io::ErrorKind::PermissionDenied);
        let service = if carrying { env.service() } else { env.plain_service() };

        let result = service.execute_group(&delete_group(), &CancelToken::none());

        assert!(!result.succeeded, "{unreadable}");
        assert!(env.binned().is_empty());
        assert!(env.entries().is_empty());
    }
}

#[test]
fn delete_of_a_sidecar_file_itself_is_not_lenient_about_it() {
    let env = Env::new();
    env.add(XMP, "rating");
    env.add(r"C:\shots\IMG_1.xmp.xmp", "of the sidecar");
    refuse(&env, XMP);

    let result = env.delete(&env.service(), XMP);

    assert!(!result.succeeded);
    assert!(env.binned().is_empty());
}

/// Makes every later journal append fail.
fn break_the_journal(disk: &FakeFileSystem, journal: &OperationJournal) {
    disk.fail(FsOp::OpenAppend, journal.path(), io::ErrorKind::PermissionDenied);
}

#[test]
fn delete_and_its_undo_say_when_the_outcome_line_cannot_be_written() {
    let env = Env::new();
    env.raw_with_sidecars();
    let (disk, journal) = (env.disk.clone(), env.journal.clone());
    env.bin.set_send_hook(Some(Arc::new(move |_: &Path| {
        break_the_journal(&disk, &journal);
        None
    })));
    let mut undo = env.undo();

    let result = env.delete(&env.service(), RAW);
    undo.register(&result);

    assert!(result.succeeded);
    assert!(!result.journal_persisted);
    assert!(result.journal_error.is_some());

    env.disk.clear_faults();
    let (disk, journal) = (env.disk.clone(), env.journal.clone());
    env.bin.set_restore_hook(Some(Arc::new(move |_: &Path| {
        break_the_journal(&disk, &journal);
        None
    })));

    let undone = undo.undo_last();

    assert!(undone.succeeded, "{:?}", undone.error_message);
    assert!(undone.journal_error.is_some());
}

#[test]
fn delete_that_fails_says_when_its_failed_line_cannot_be_written() {
    let env = Env::new();
    env.raw_with_sidecars();
    let (disk, journal) = (env.disk.clone(), env.journal.clone());
    env.bin.set_send_hook(Some(Arc::new(move |_: &Path| {
        break_the_journal(&disk, &journal);
        Some(io::Error::other("in use"))
    })));

    let result = env.delete(&env.service(), RAW);

    assert!(!result.succeeded);
    assert!(!result.journal_persisted);
    assert!(result.journal_error.is_some());
}

#[test]
fn copy_that_leaves_a_member_it_cannot_inspect_is_still_reported_as_incomplete() {
    let env = Env::new();
    env.add(RAW, "raw");
    env.add(XMP, "x");
    let hooks = Arc::new(HookFileSystem::new(env.disk.clone()));
    let disk = env.disk.clone();
    hooks.set_copy_hook(Some(Arc::new(move |from: &Path, _: &Path| {
        (from == Path::new(XMP)).then(|| {
            // The copy of the photo can no longer be looked at.
            disk.fail(
                FsOp::Stat,
                r"C:\shots\Sorted\IMG_1.cr2",
                io::ErrorKind::PermissionDenied,
            );
            io::Error::other("sidecar refused")
        })
    })));
    let service = FileActionService::new(env.journal.clone(), hooks, Arc::new(FakeClock::new()), env.bin.clone())
        .with_carry_sidecars(Arc::new(|| true));
    let mut request = FileActionRequest::new(RAW, FileOperationType::Copy);
    request.destination = Some("Sorted".to_owned());

    let result = service.execute(&request, &CancelToken::none());

    assert!(!result.succeeded);
    assert!(!result.source_removed);
    assert!(result.rollback_incomplete);
    let error = result.error.expect("message");
    assert!(error.contains("check Recovery"), "{error}");
    assert!(!error.contains("destination folder"), "{error}");
}

// Undo of a Delete

fn deleted(env: &Env) -> UndoService {
    env.raw_with_sidecars();
    let mut undo = env.undo();
    let result = env.delete(&env.service(), RAW);
    assert!(result.succeeded, "{:?}", result.error);
    undo.register(&result);
    undo
}

fn undo_lines(env: &Env) -> Vec<JournalEntry> {
    env.entries().into_iter().filter(|e| e.undo == Some(true)).collect()
}

#[test]
fn undo_of_a_delete_restores_the_photo_and_its_sidecars() {
    let env = Env::new();
    let mut undo = deleted(&env);

    let result = undo.undo_last();

    assert!(result.succeeded, "{:?}", result.error_message);
    assert_eq!(result.error_message, None);
    assert_eq!(result.operation, Some(FileOperationType::Recycle));
    assert_eq!(result.restored_paths, Some(ALL_FOUR.map(str::to_owned).to_vec()));
    assert!(ALL_FOUR.iter().all(|path| env.exists(path)));
    let lines = undo_lines(&env);
    assert_eq!(lines.last().map(|e| e.state), Some(JournalState::Committed));
    assert_eq!(manifest(lines.last().expect("line")), ALL_FOUR);
    assert!(!undo.has_last_undo_action());
}

#[test]
fn undo_of_a_delete_with_a_sidecars_place_taken_returns_the_photo_and_reports_it() {
    let env = Env::new();
    let mut undo = deleted(&env);
    env.add(XMP, "a newer one");

    let result = undo.undo_last();

    assert!(result.succeeded, "{:?}", result.error_message);
    let note = result.error_message.expect("note");
    assert!(
        note.contains("IMG_1.xmp") && note.contains("could not be returned"),
        "{note}"
    );
    assert_eq!(
        result.restored_paths,
        Some([RAW, ACR, QUALIFIED].map(str::to_owned).to_vec())
    );
    assert_eq!(env.disk.file_content(XMP).as_deref(), Some(&b"a newer one"[..]));
    assert_eq!(env.binned(), paths(&[XMP]), "the old one stays in the bin");
    for line in undo_lines(&env) {
        assert_eq!(manifest(&line), [RAW, ACR, QUALIFIED]);
    }
}

#[test]
fn undo_of_a_delete_is_not_held_up_by_a_sidecar_place_that_cannot_be_inspected() {
    for (unreadable, succeeds) in [(XMP, true), (RAW, false)] {
        let env = Env::new();
        let mut undo = deleted(&env);
        env.disk.fail(FsOp::Stat, unreadable, io::ErrorKind::PermissionDenied);

        let result = undo.undo_last();

        assert_eq!(result.succeeded, succeeds, "{unreadable}: {:?}", result.error_message);
        if succeeds {
            assert!(result.error_message.expect("note").contains("IMG_1.xmp"));
            assert_eq!(env.binned(), paths(&[XMP]));
        } else {
            assert_eq!(env.binned(), paths(&ALL_FOUR));
        }
    }
}

#[test]
fn undo_of_a_delete_reports_a_sidecar_the_bin_does_not_give_back() {
    for failing in [true, false] {
        let env = Env::new();
        let mut undo = deleted(&env);
        if failing {
            env.bin.set_restore_hook(Some(Arc::new(|path: &Path| {
                (path == Path::new(ACR)).then(|| io::Error::other("shell failed"))
            })));
        } else {
            // Emptied from the bin: the restore finds nothing.
            let taken = env.disk.clone();
            env.bin.set_restore_hook(Some(Arc::new(move |path: &Path| {
                if path == Path::new(ACR) {
                    taken.add_file(ACR, b"someone else's");
                }
                None
            })));
        }

        let result = undo.undo_last();

        assert!(result.succeeded, "{failing}: {:?}", result.error_message);
        assert!(result.error_message.expect("note").contains("IMG_1.acr"), "{failing}");
        let lines = undo_lines(&env);
        assert_eq!(manifest(&lines[0]), ALL_FOUR, "what was intended");
        let last = lines.last().expect("line");
        assert_eq!(last.state, JournalState::Committed);
        assert_eq!(manifest(last), [RAW, XMP, QUALIFIED], "what came back");
        assert!(!undo.has_last_undo_action());
    }
}

#[test]
fn undo_of_a_delete_counts_a_sidecar_already_back_as_restored_and_overwrites_nothing() {
    let env = Env::new();
    let mut undo = deleted(&env);
    let written = env
        .entries()
        .first()
        .and_then(|e| e.group_members.as_ref())
        .map(|members| members[1].last_write_utc.value)
        .expect("xmp stamp");
    // Put back by hand: the journaled size and time. The other content proves nothing is written over it.
    env.disk.add_file_at(XMP, b"rating 9", written);

    let result = undo.undo_last();

    assert!(result.succeeded, "{:?}", result.error_message);
    assert_eq!(result.error_message, None);
    assert_eq!(result.restored_paths, Some(ALL_FOUR.map(str::to_owned).to_vec()));
    assert_eq!(env.disk.file_content(XMP).as_deref(), Some(&b"rating 9"[..]));
    assert_eq!(env.binned(), paths(&[XMP]), "the deleted one stays in the bin");
    let lines = undo_lines(&env);
    assert_eq!(manifest(lines.last().expect("line")), ALL_FOUR);
}

#[test]
fn undo_of_a_delete_that_cannot_bring_the_photo_back_restores_nothing() {
    let env = Env::new();
    let mut undo = deleted(&env);
    env.bin.set_restore_hook(Some(Arc::new(|path: &Path| {
        (path == Path::new(RAW)).then(|| io::Error::other("shell failed"))
    })));

    let result = undo.undo_last();

    assert!(!result.succeeded);
    assert_eq!(env.binned(), paths(&ALL_FOUR));
    assert!(undo.has_last_undo_action());
}

#[test]
fn undo_of_a_group_delete_is_lenient_about_sidecars_only_with_carrying_on() {
    for carrying in [true, false] {
        let env = Env::new();
        capture(&env);
        let service = if carrying { env.service() } else { env.plain_service() };
        let mut undo = env.undo();
        let result = service.execute_group(&delete_group(), &CancelToken::none());
        undo.register_group(&result);
        env.add(XMP, "a newer one");

        let undone = undo.undo_last();

        assert_eq!(undone.succeeded, carrying, "{:?}", undone.error_message);
        assert_eq!(env.exists(JPG), carrying);
        assert_eq!(env.exists(RAW), carrying);
    }
}

#[test]
fn undo_retry_with_a_sidecars_place_taken_does_not_journal_it_as_returned() {
    // The RAW fails to come back once; before the retry another file takes the sidecar's place.
    for by_hand in [false, true] {
        let env = Env::new();
        capture(&env);
        let mut undo = env.undo();
        let result = env.service().execute_group(&delete_group(), &CancelToken::none());
        undo.register_group(&result);
        let fail = Arc::new(AtomicBool::new(true));
        let armed = Arc::clone(&fail);
        env.bin.set_restore_hook(Some(Arc::new(move |path: &Path| {
            (path == Path::new(RAW) && armed.swap(false, Ordering::SeqCst)).then(|| io::Error::other("sharing"))
        })));
        assert!(!undo.undo_last().succeeded);
        env.add(XMP, "a newer one");
        if by_hand {
            // Nothing is left to restore: the retry resolves without a journal line of its own.
            for member in result.members.iter().map(|m| &m.member) {
                if member.source == RAW || member.source == ACR || member.source == JPG_XMP {
                    let size = u64::try_from(member.size).expect("size");
                    let restored = env
                        .bin
                        .try_restore(Path::new(&member.source), size, member.last_write_utc.value)
                        .expect("restore");
                    assert!(restored, "{}", member.source);
                }
            }
        }

        let second = undo.undo_last();

        assert!(second.succeeded, "{by_hand}: {:?}", second.error_message);
        assert!(second.error_message.expect("note").contains("IMG_1.xmp"), "{by_hand}");
        let committed: Vec<JournalEntry> = undo_lines(&env)
            .into_iter()
            .filter(|e| e.state == JournalState::Committed)
            .collect();
        assert!(!committed.is_empty(), "{by_hand}");
        for line in committed {
            assert!(!manifest(&line).contains(&XMP), "{by_hand}: {:?}", manifest(&line));
        }
    }
}

// Crash points between members, then the next start

/// The verdict of the Recovery window for the latest line of `journal`.
fn check(env: &Env, entry: &JournalEntry) -> RecoveryVerdict {
    RecoveryFileCheck::new(env.disk.clone())
        .with_recycle_bin(env.bin.clone())
        .with_carry_sidecars(Arc::new(|| true))
        .check(entry)
        .verdict
}

fn retry_service(env: &Env, journal: Arc<OperationJournal>) -> RecoveryRetryService {
    RecoveryRetryService::new(
        journal,
        env.disk.clone(),
        Arc::new(FakeClock::new()),
        Arc::new(EnglishRecoveryRetryTexts),
    )
    .with_recycle_bin(env.bin.clone())
    .with_carry_sidecars(Arc::new(|| true))
}

/// Reconciles as the next start does and returns the only line it judged.
fn reconcile(journal: &OperationJournal) -> JournalEntry {
    journal.reconcile_pending_operations(None).expect("reconcile");
    let mut latest = None;
    journal
        .read_entries(&mut |entry| latest = Some(entry))
        .expect("read journal");
    latest.expect("a line")
}

#[test]
fn delete_interrupted_between_members_is_reconciled_and_finished_by_a_retry() {
    // The process dies right before file number `dies_at` goes to the bin.
    for (dies_at, path) in ALL_FOUR.into_iter().enumerate() {
        let env = Env::new();
        env.raw_with_sidecars();
        env.bin.set_send_hook(Some(Arc::new(move |sent: &Path| {
            assert!(sent != Path::new(path), "process died");
            None
        })));
        let service = env.service();
        assert!(catch_unwind(AssertUnwindSafe(|| env.delete(&service, RAW))).is_err());
        env.bin.set_send_hook(None);
        assert_eq!(env.binned(), paths(&ALL_FOUR[..dies_at]));

        let journal = Env::open_journal(&env.disk, &env.bin);
        let failed = reconcile(&journal);

        assert_eq!(failed.state, JournalState::Failed, "{dies_at}");
        assert_eq!(manifest(&failed), ALL_FOUR);
        assert_eq!(check(&env, &failed), RecoveryVerdict::CanRetry, "{dies_at}");

        let retried = retry_service(&env, journal)
            .retry_move_or_copy(&failed, false, &CancelToken::none())
            .expect("not cancelled");

        assert!(retried.succeeded, "{dies_at}: {}", retried.message);
        assert_eq!(env.binned(), paths(&ALL_FOUR), "{dies_at}");
        assert_eq!(env.last_entry().state, JournalState::Committed);
    }
}

/// The journal as it was before its outcome line was written.
fn drop_last_line(env: &Env) {
    let path = env.journal.path().to_owned();
    let text = String::from_utf8(env.disk.file_content(&path).expect("journal")).expect("utf-8");
    let first_line = text.split_inclusive('\n').next().expect("a line");
    env.disk.add_file(&path, first_line.as_bytes());
}

#[test]
fn delete_interrupted_before_the_outcome_line_is_reconciled_as_committed() {
    let env = Env::new();
    env.raw_with_sidecars();
    assert!(env.delete(&env.service(), RAW).succeeded);
    drop_last_line(&env);

    let line = reconcile(&Env::open_journal(&env.disk, &env.bin));

    assert_eq!(line.state, JournalState::Committed);
    assert_eq!(manifest(&line), ALL_FOUR);
}

#[test]
fn move_interrupted_between_members_is_reconciled_and_finished_by_a_retry() {
    for (dies_at, path) in ALL_FOUR.into_iter().enumerate() {
        let env = Env::new();
        env.raw_with_sidecars();
        let disk = env.disk.clone();
        let mover: MoveOverride = Arc::new(move |from: &Path, to: &Path| {
            assert!(from != Path::new(path), "process died");
            disk.move_file(from, to)
        });
        let service = env.service().with_move_override(mover);
        let mut request = FileActionRequest::new(RAW, FileOperationType::Move);
        request.destination = Some("Sorted".to_owned());
        assert!(catch_unwind(AssertUnwindSafe(|| service.execute(&request, &CancelToken::none()))).is_err());

        let journal = Env::open_journal(&env.disk, &env.bin);
        let failed = reconcile(&journal);

        assert_eq!(failed.state, JournalState::Failed, "{dies_at}");
        assert_eq!(check(&env, &failed), RecoveryVerdict::CanRetry, "{dies_at}");

        let retried = retry_service(&env, journal)
            .retry_move_or_copy(&failed, false, &CancelToken::none())
            .expect("not cancelled");

        assert!(retried.succeeded, "{dies_at}: {}", retried.message);
        for source in ALL_FOUR {
            assert!(!env.exists(source), "{dies_at} {source}");
            assert!(
                env.exists(&source.replace(r"\shots\", r"\shots\Sorted\")),
                "{dies_at} {source}"
            );
        }
    }
}

#[test]
fn undo_of_a_delete_interrupted_between_members_can_be_finished_by_a_retry() {
    let env = Env::new();
    let mut undo = deleted(&env);
    env.bin.set_restore_hook(Some(Arc::new(|path: &Path| {
        assert!(path != Path::new(ACR), "process died");
        None
    })));
    assert!(catch_unwind(AssertUnwindSafe(|| undo.undo_last())).is_err());
    env.bin.set_restore_hook(None);

    let journal = Env::open_journal(&env.disk, &env.bin);
    let failed = reconcile(&journal);

    assert_eq!((failed.state, failed.undo), (JournalState::Failed, Some(true)));
    assert_eq!(check(&env, &failed), RecoveryVerdict::CanRetry);
    let retried = retry_service(&env, journal)
        .retry_move_or_copy(&failed, false, &CancelToken::none())
        .expect("not cancelled");
    assert!(retried.succeeded, "{}", retried.message);
    assert!(ALL_FOUR.iter().all(|path| env.exists(path)));
}

// Recovery retry: a sidecar never holds up the photo, and never goes without it

const AWAY: &str = r"C:\elsewhere\IMG_1.cr2";
const JPG_ALONE: &str = r"C:\shots\IMG_1.jpg";

/// Deletes `photo` while the Recycle Bin refuses it and returns the Failed line.
fn failed_delete(env: &Env, photo: &'static str) -> JournalEntry {
    refuse(env, photo);
    assert!(!env.delete(&env.service(), photo).succeeded);
    env.bin.set_send_hook(None);
    let failed = env.last_entry();
    assert_eq!(failed.state, JournalState::Failed);
    failed
}

fn retry(env: &Env, failed: &JournalEntry) -> RecoveryRetryResult {
    retry_service(env, env.journal.clone())
        .retry_move_or_copy(failed, false, &CancelToken::none())
        .expect("not cancelled")
}

#[test]
fn retry_never_recycles_the_sidecars_of_a_photo_that_left_without_the_recycle_bin() {
    // Moved by hand, or the bin cannot say whether it holds the photo.
    for bin_cannot_answer in [false, true] {
        let env = Env::new();
        env.raw_with_sidecars();
        let failed = failed_delete(&env, RAW);
        env.disk.add_dir(r"C:\elsewhere");
        if bin_cannot_answer {
            env.bin.send_to_recycle_bin(Path::new(RAW)).expect("recycled by hand");
            env.bin
                .set_contains_hook(Some(Arc::new(|_: &Path| Some(io::Error::other("no answer")))));
        } else {
            env.disk
                .move_file(Path::new(RAW), Path::new(AWAY))
                .expect("moved by hand");
        }
        let lines = env.entries().len();

        let result = retry(&env, &failed);

        assert!(!result.succeeded, "{bin_cannot_answer}: {}", result.message);
        assert!(
            result.message.contains("IMG_1.xmp, IMG_1.acr, IMG_1.cr2.xmp"),
            "{}",
            result.message
        );
        assert!([XMP, ACR, QUALIFIED].iter().all(|path| env.exists(path)));
        assert_eq!(env.entries().len(), lines, "nothing is journaled");
    }
}

/// The photo is done and only a sidecar that cannot be acted on is left: the retry names it.
#[test]
fn retry_of_a_delete_with_only_a_stuck_sidecar_left_names_it() {
    for unreadable in [false, true] {
        let env = Env::new();
        env.raw_with_sidecars();
        env.bin.set_send_hook(Some(Arc::new(|sent: &Path| {
            assert!(sent != Path::new(QUALIFIED), "process died");
            None
        })));
        let service = env.service();
        assert!(catch_unwind(AssertUnwindSafe(|| env.delete(&service, RAW))).is_err());
        env.bin.set_send_hook(None);
        let journal = Env::open_journal(&env.disk, &env.bin);
        let failed = reconcile(&journal);
        // Listed with a Retry; the sidecar changes before it is pressed.
        assert_eq!(check(&env, &failed), RecoveryVerdict::CanRetry);
        if unreadable {
            env.disk.fail(FsOp::Stat, QUALIFIED, io::ErrorKind::PermissionDenied);
        } else {
            env.add(QUALIFIED, "a newer one");
        }
        let lines = env.entries().len();

        let result = retry_service(&env, journal)
            .retry_move_or_copy(&failed, false, &CancelToken::none())
            .expect("not cancelled");

        assert!(!result.succeeded && !result.superseded, "{unreadable}: {result:?}");
        assert_eq!(
            result.message, "Sidecar left in place (it could not be moved to the Recycle Bin): IMG_1.cr2.xmp.",
            "{unreadable}"
        );
        assert_eq!(env.binned(), paths(&ALL_FOUR[..3]));
        assert_eq!(env.entries().len(), lines, "nothing is journaled");
    }
}

#[test]
fn retry_of_an_undo_with_only_a_stuck_sidecar_left_names_it() {
    let env = Env::new();
    let mut undo = deleted(&env);
    env.bin.set_restore_hook(Some(Arc::new(|path: &Path| {
        assert!(path != Path::new(QUALIFIED), "process died");
        None
    })));
    assert!(catch_unwind(AssertUnwindSafe(|| undo.undo_last())).is_err());
    env.bin.set_restore_hook(None);
    let journal = Env::open_journal(&env.disk, &env.bin);
    let failed = reconcile(&journal);
    env.add(QUALIFIED, "a newer one");

    let result = retry_service(&env, journal)
        .retry_move_or_copy(&failed, false, &CancelToken::none())
        .expect("not cancelled");

    assert!(!result.succeeded && !result.superseded, "{result:?}");
    assert_eq!(
        result.message,
        "The photo is back, but these sidecars could not be returned: IMG_1.cr2.xmp."
    );
    assert_eq!(env.disk.file_content(QUALIFIED).as_deref(), Some(&b"a newer one"[..]));
    assert_eq!(env.binned(), paths(&[QUALIFIED]));
}

#[test]
fn retry_leaves_a_sidecar_that_belongs_to_another_photo_now() {
    for newcomer in [RAW, r"C:\shots\IMG_1.png"] {
        let env = Env::new();
        env.add(JPG_ALONE, "jpg");
        env.add(XMP, "rating");
        let failed = failed_delete(&env, JPG_ALONE);
        env.add(newcomer, "new");

        let result = retry(&env, &failed);

        assert!(result.succeeded, "{newcomer}: {}", result.message);
        assert!(result.message.contains("IMG_1.xmp"), "{}", result.message);
        assert!(env.exists(XMP), "{newcomer}");
        assert_eq!(env.binned(), paths(&[JPG_ALONE]));
        let line = env.last_entry();
        assert_eq!(line.state, JournalState::Committed);
        assert_eq!(manifest(&line), [JPG_ALONE]);
    }
}

#[test]
fn retry_is_not_held_up_by_a_sidecar_that_cannot_go() {
    // (what happens to the .xmp, whether it is still there afterwards)
    for case in [
        "edited",
        "locked",
        "gone but unconfirmed",
        "too big for the bin",
        "unreadable",
    ] {
        let env = Env::new();
        env.raw_with_sidecars();
        let failed = failed_delete(&env, RAW);
        match case {
            "edited" => env.add(XMP, "rating 5, edited since"),
            "locked" => refuse(&env, XMP),
            "gone but unconfirmed" => {
                let disk = env.disk.clone();
                env.bin.set_send_hook(Some(Arc::new(move |sent: &Path| {
                    (sent == Path::new(XMP)).then(|| {
                        disk.delete(sent).expect("delete");
                        io::Error::other("aborted")
                    })
                })));
            }
            "too big for the bin" => env.bin.set_capacity(Some(10)),
            _ => env.disk.fail(FsOp::Stat, XMP, io::ErrorKind::PermissionDenied),
        }
        assert_eq!(check(&env, &failed), RecoveryVerdict::CanRetry, "{case}");

        let result = retry(&env, &failed);

        assert!(result.succeeded, "{case}: {}", result.message);
        assert!(result.message.contains("IMG_1.xmp"), "{case}: {}", result.message);
        env.disk.clear_faults();
        let line = env.last_entry();
        assert_eq!(line.state, JournalState::Committed, "{case}");
        if case == "gone but unconfirmed" {
            assert!(
                result.message.contains("may not be in the Recycle Bin"),
                "{}",
                result.message
            );
            assert_eq!(manifest(&line), ALL_FOUR, "it is gone, so the line keeps it");
        } else {
            assert!(env.exists(XMP), "{case}");
            assert!(!manifest(&line).contains(&XMP), "{case}: {:?}", manifest(&line));
            assert!(env.binned().contains(&PathBuf::from(RAW)), "{case}");
            assert!(!env.exists(ACR), "{case}: the other sidecars still go");
        }
    }
}

#[test]
fn retry_with_carrying_on_keeps_a_group_sidecar_until_every_photo_is_in_the_bin() {
    for confirmed in [true, false] {
        let env = Env::new();
        capture(&env);
        refuse(&env, RAW);
        assert!(
            !env.service()
                .execute_group(&delete_group(), &CancelToken::none())
                .succeeded
        );
        env.bin.set_send_hook(None);
        let failed = env.last_entry();
        if !confirmed {
            env.disk.add_dir(r"C:\elsewhere");
            env.disk
                .move_file(Path::new(RAW), Path::new(AWAY))
                .expect("moved by hand");
        }

        let result = retry(&env, &failed);

        assert_eq!(result.succeeded, confirmed, "{}", result.message);
        assert_eq!(env.exists(XMP), !confirmed);
        assert_eq!(env.exists(ACR), !confirmed);
    }
}

#[test]
fn retry_of_an_undo_is_not_held_up_by_a_sidecar() {
    // (the file whose restore the process dies on, what then happens at the .xmp)
    for (dies_at, case) in [
        (RAW, "place taken"),
        (XMP, "place taken"),
        (RAW, "unreadable"),
        (RAW, "bin refuses"),
    ] {
        let env = Env::new();
        let mut undo = deleted(&env);
        env.bin.set_restore_hook(Some(Arc::new(move |path: &Path| {
            assert!(path != Path::new(dies_at), "process died");
            None
        })));
        assert!(catch_unwind(AssertUnwindSafe(|| undo.undo_last())).is_err());
        env.bin.set_restore_hook(None);
        let journal = Env::open_journal(&env.disk, &env.bin);
        let failed = reconcile(&journal);
        match case {
            "place taken" => env.add(XMP, "a newer one"),
            "unreadable" => env.disk.fail(FsOp::Stat, XMP, io::ErrorKind::PermissionDenied),
            _ => env.bin.set_restore_hook(Some(Arc::new(|path: &Path| {
                (path == Path::new(XMP)).then(|| io::Error::other("shell failed"))
            }))),
        }
        assert_eq!(check(&env, &failed), RecoveryVerdict::CanRetry, "{dies_at} {case}");

        let result = retry_service(&env, journal)
            .retry_move_or_copy(&failed, false, &CancelToken::none())
            .expect("not cancelled");

        assert!(result.succeeded, "{dies_at} {case}: {}", result.message);
        assert!(result.message.contains("IMG_1.xmp"), "{case}: {}", result.message);
        assert!([RAW, ACR, QUALIFIED].iter().all(|path| env.exists(path)), "{case}");
        env.disk.clear_faults();
        let line = env.last_entry();
        assert_eq!(line.state, JournalState::Committed);
        assert_eq!(manifest(&line), [RAW, ACR, QUALIFIED], "{dies_at} {case}");
    }
}

#[test]
fn retry_with_carrying_off_keeps_the_strict_rules() {
    let env = Env::new();
    env.raw_with_sidecars();
    let failed = failed_delete(&env, RAW);
    env.add(XMP, "rating 5, edited since");

    let verdict = RecoveryFileCheck::new(env.disk.clone()).check(&failed).verdict;
    let result = RecoveryRetryService::new(
        env.journal.clone(),
        env.disk.clone(),
        Arc::new(FakeClock::new()),
        Arc::new(EnglishRecoveryRetryTexts),
    )
    .with_recycle_bin(env.bin.clone())
    .with_carry_sidecars(Arc::new(|| false))
    .retry_move_or_copy(&failed, false, &CancelToken::none())
    .expect("not cancelled");

    assert_eq!(verdict, RecoveryVerdict::NotRecycled);
    assert!(!result.succeeded);
    assert!(env.binned().is_empty());
    assert!(
        !check_switched_off(&env, &failed).sidecars_held,
        "the edited sidecar is the reason"
    );
}

// Undo and cancel leave no stray Recovery line

/// The journal Ids whose latest line still waits in the Recovery window.
fn open_lines(env: &Env) -> Vec<String> {
    let mut latest: Vec<(String, JournalState)> = Vec::new();
    for entry in env.entries() {
        latest.retain(|(id, _)| *id != entry.id);
        latest.push((entry.id, entry.state));
    }
    latest
        .into_iter()
        .filter(|(_, state)| matches!(state, JournalState::Failed | JournalState::Prepared))
        .map(|(id, _)| id)
        .collect()
}

#[test]
fn a_repeated_undo_of_a_delete_reuses_its_failed_line() {
    let env = Env::new();
    let mut undo = deleted(&env);
    env.bin.set_restore_hook(Some(Arc::new(|path: &Path| {
        (path == Path::new(RAW)).then(|| io::Error::other("shell failed"))
    })));

    assert!(!undo.undo_last().succeeded);
    assert!(!undo.undo_last().succeeded);
    assert_eq!(open_lines(&env).len(), 1, "one open line, not one per try");

    env.bin.set_restore_hook(None);
    let result = undo.undo_last();

    assert!(result.succeeded, "{:?}", result.error_message);
    assert_eq!(open_lines(&env), Vec::<String>::new());
}

/// Cancels `token` when the service stamps a journal line: after every check before the Prepared line. `meanwhile` is what
/// another program does at that moment.
struct CancelOnStamp {
    token: CancelToken,
    meanwhile: Box<dyn Fn() + Send + Sync>,
}

impl Clock for CancelOnStamp {
    fn utc_now(&self) -> DateTimeUtc {
        self.token.cancel();
        (self.meanwhile)();
        FakeClock::new().utc_now()
    }
}

/// A carrying service whose token is cancelled right before the Prepared line.
fn cancelling_service(env: &Env, meanwhile: Box<dyn Fn() + Send + Sync>) -> (FileActionService, CancelToken) {
    let token = CancelToken::new();
    let clock = CancelOnStamp {
        token: token.clone(),
        meanwhile,
    };
    let service = FileActionService::new(env.journal.clone(), env.disk.clone(), Arc::new(clock), env.bin.clone())
        .with_carry_sidecars(Arc::new(|| true));
    (service, token)
}

#[test]
fn delete_with_sidecars_cancelled_before_any_file_goes_is_dismissed() {
    // Another program takes a sidecar away at that moment: then the line stays for the user to look at.
    for touched in [false, true] {
        let env = Env::new();
        env.raw_with_sidecars();
        let disk = env.disk.clone();
        let (service, cancel) = cancelling_service(
            &env,
            Box::new(move || {
                if touched {
                    let _ = disk.delete(Path::new(XMP));
                }
            }),
        );

        let result = service.execute(&FileActionRequest::new(RAW, FileOperationType::Recycle), &cancel);

        assert!(!result.succeeded);
        assert!(!result.source_removed);
        assert!(env.binned().is_empty());
        let expected = if touched {
            JournalState::Failed
        } else {
            JournalState::Dismissed
        };
        assert_eq!(env.last_entry().state, expected, "{touched}");
    }
}

#[test]
fn capture_group_delete_cancelled_before_any_file_goes_keeps_the_failed_line() {
    let env = Env::new();
    capture(&env);
    let (service, cancel) = cancelling_service(&env, Box::new(|| {}));

    let result = service.execute_group(&delete_group(), &cancel);

    assert!(!result.succeeded);
    assert!(env.binned().is_empty());
    assert_eq!(env.last_entry().state, JournalState::Failed, "as in C#");
}

#[test]
fn a_repeated_undo_of_a_capture_group_delete_adds_a_line_each_time_like_the_csharp_app() {
    let env = Env::new();
    capture(&env);
    let mut undo = env.undo();
    let result = env.service().execute_group(&delete_group(), &CancelToken::none());
    undo.register_group(&result);
    env.bin.set_restore_hook(Some(Arc::new(|path: &Path| {
        (path == Path::new(JPG)).then(|| io::Error::other("shell failed"))
    })));

    assert!(!undo.undo_last().succeeded);
    assert!(!undo.undo_last().succeeded);

    assert_eq!(open_lines(&env).len(), 2);
}

/// A failed Delete of the RAW whose photo the user then recycled by hand: only the sidecars are left to do.
fn photo_recycled_by_hand(env: &Env) -> JournalEntry {
    env.add(RAW, "raw");
    env.add(XMP, "rating");
    let failed = failed_delete(env, RAW);
    env.bin.send_to_recycle_bin(Path::new(RAW)).expect("recycled by hand");
    failed
}

#[test]
fn retry_never_sends_a_sidecar_to_a_drive_that_lost_its_recycle_bin() {
    let env = Env::new();
    let failed = photo_recycled_by_hand(&env);
    env.bin.set_can_recycle(false);

    let result = retry(&env, &failed);

    assert!(result.succeeded, "{}", result.message);
    assert!(env.exists(XMP));
    assert_eq!(env.binned(), paths(&[RAW]));
    assert!(env.bin.permanently_deleted().is_empty());
}

#[test]
fn retry_deletes_a_permanent_sidecar_only_while_the_setting_allows_it() {
    for allowed in [false, true] {
        let env = Env::new();
        let mut failed = photo_recycled_by_hand(&env);
        for member in failed.group_members.iter_mut().flatten() {
            member.permanent = member.source == XMP;
        }
        env.journal.append(&failed).expect("append");
        env.bin.set_can_recycle(false);
        // The shell deletes the file and still reports a failure: gone for good is what was asked for.
        let disk = env.disk.clone();
        env.bin.set_delete_permanently_hook(Some(Arc::new(move |path: &Path| {
            disk.delete(path).expect("delete");
            Some(io::Error::other("aborted"))
        })));

        let result = retry_service(&env, env.journal.clone())
            .with_allow_permanent_delete(Arc::new(move || allowed))
            .retry_move_or_copy(&failed, false, &CancelToken::none())
            .expect("not cancelled");

        assert!(result.succeeded, "{allowed}: {}", result.message);
        assert_eq!(env.exists(XMP), !allowed);
        assert_eq!(result.message.contains("IMG_1.xmp"), !allowed, "{}", result.message);
    }
}

/// Says a sidecar was restored without restoring it.
struct LyingBin(Arc<FakeRecycleBin>);

impl RecycleBin for LyingBin {
    fn send_to_recycle_bin(&self, path: &Path) -> io::Result<()> {
        self.0.send_to_recycle_bin(path)
    }

    fn can_recycle(&self, path: &Path) -> bool {
        self.0.can_recycle(path)
    }

    fn delete_permanently(&self, path: &Path) -> io::Result<()> {
        self.0.delete_permanently(path)
    }

    fn try_restore(&self, path: &Path, size: u64, written: DateTimeUtc) -> io::Result<bool> {
        if path == Path::new(XMP) {
            return Ok(true);
        }
        self.0.try_restore(path, size, written)
    }

    fn fits_in_recycle_bin(&self, path: &Path, size: u64) -> bool {
        self.0.fits_in_recycle_bin(path, size)
    }
}

#[test]
fn retry_of_an_undo_does_not_count_a_sidecar_that_is_not_back() {
    let env = Env::new();
    let mut undo = deleted(&env);
    env.bin.set_restore_hook(Some(Arc::new(|path: &Path| {
        assert!(path != Path::new(RAW), "process died");
        None
    })));
    assert!(catch_unwind(AssertUnwindSafe(|| undo.undo_last())).is_err());
    env.bin.set_restore_hook(None);
    let journal = Env::open_journal(&env.disk, &env.bin);
    let failed = reconcile(&journal);

    let result = RecoveryRetryService::new(
        journal,
        env.disk.clone(),
        Arc::new(FakeClock::new()),
        Arc::new(EnglishRecoveryRetryTexts),
    )
    .with_recycle_bin(Arc::new(LyingBin(env.bin.clone())))
    .with_carry_sidecars(Arc::new(|| true))
    .retry_move_or_copy(&failed, false, &CancelToken::none())
    .expect("not cancelled");

    assert!(result.succeeded, "{}", result.message);
    assert!(result.message.contains("IMG_1.xmp"), "{}", result.message);
    assert_eq!(manifest(&env.last_entry()), [RAW, ACR, QUALIFIED]);
}

// The Recovery window offers no Retry the sidecar rule would refuse

/// A failed Delete of the RAW whose photo then left the folder by `leaves`: the sidecar is all that remains.
fn photo_gone_from_the_folder(env: &Env, leaves: &str) -> JournalEntry {
    env.add(RAW, "raw");
    env.add(XMP, "rating");
    let mut failed = failed_delete(env, RAW);
    match leaves {
        "moved away" => {
            env.disk.add_dir(r"C:\elsewhere");
            env.disk
                .move_file(Path::new(RAW), Path::new(AWAY))
                .expect("moved by hand");
        }
        "deleted for good" => env.disk.delete(Path::new(RAW)).expect("deleted by hand"),
        "journaled permanent" => {
            for member in failed.group_members.iter_mut().flatten() {
                member.permanent = member.source == RAW;
            }
            env.journal.append(&failed).expect("append");
            env.disk.delete(Path::new(RAW)).expect("deleted for good");
        }
        _ => {
            env.bin.send_to_recycle_bin(Path::new(RAW)).expect("recycled by hand");
            env.bin
                .set_contains_hook(Some(Arc::new(|_: &Path| Some(io::Error::other("no answer")))));
        }
    }
    failed
}

#[test]
fn check_offers_no_retry_when_only_sidecars_remain_and_the_photo_is_not_in_the_bin() {
    for leaves in [
        "moved away",
        "deleted for good",
        "journaled permanent",
        "bin cannot answer",
    ] {
        let env = Env::new();
        let failed = photo_gone_from_the_folder(&env, leaves);

        assert_eq!(check(&env, &failed), RecoveryVerdict::NotRecycled, "{leaves}");
        let held = RecoveryFileCheck::new(env.disk.clone())
            .with_recycle_bin(env.bin.clone())
            .with_carry_sidecars(Arc::new(|| true))
            .check(&failed)
            .sidecars_held;
        assert!(held, "{leaves}");

        let result = retry(&env, &failed);
        assert!(!result.succeeded, "{leaves}: {}", result.message);
        assert!(env.exists(XMP), "{leaves}");
    }
}

#[test]
fn check_ignores_a_stuck_sidecar_when_deciding_that_the_rest_would_be_held() {
    let env = Env::new();
    env.raw_with_sidecars();
    let failed = failed_delete(&env, RAW);
    env.disk.delete(Path::new(RAW)).expect("deleted by hand");
    env.add(XMP, "a newer one");

    assert_eq!(check(&env, &failed), RecoveryVerdict::NotRecycled);
    assert!(!retry(&env, &failed).succeeded);
}

#[test]
fn check_still_offers_the_retry_when_the_photo_is_in_the_bin_or_back_in_its_place() {
    let env = Env::new();
    let failed = photo_recycled_by_hand(&env);
    assert_eq!(check(&env, &failed), RecoveryVerdict::CanRetry);

    let env = Env::new();
    env.raw_with_sidecars();
    let failed = failed_delete(&env, RAW);
    assert_eq!(check(&env, &failed), RecoveryVerdict::CanRetry);
}

// R4c: a line written while the switch was on, retried after it was turned off

fn check_switched_off(env: &Env, failed: &JournalEntry) -> pr_core::file_actions::recovery_check::RecoveryCheckResult {
    RecoveryFileCheck::new(env.disk.clone())
        .with_recycle_bin(env.bin.clone())
        .with_carry_sidecars(Arc::new(|| false))
        .check(failed)
}

fn retry_switched_off(env: &Env, failed: &JournalEntry) -> RecoveryRetryResult {
    RecoveryRetryService::new(
        env.journal.clone(),
        env.disk.clone(),
        Arc::new(FakeClock::new()),
        Arc::new(EnglishRecoveryRetryTexts),
    )
    .with_recycle_bin(env.bin.clone())
    .with_carry_sidecars(Arc::new(|| false))
    .retry_move_or_copy(failed, false, &CancelToken::none())
    .expect("not cancelled")
}

#[test]
fn switched_off_check_and_retry_still_hold_the_sidecars_of_a_photo_that_is_not_in_the_bin() {
    for leaves in ["moved away", "deleted for good", "bin cannot answer"] {
        let env = Env::new();
        let failed = photo_gone_from_the_folder(&env, leaves);
        let lines = env.entries().len();

        let checked = check_switched_off(&env, &failed);
        let result = retry_switched_off(&env, &failed);

        assert_eq!(checked.verdict, RecoveryVerdict::NotRecycled, "{leaves}");
        assert!(checked.sidecars_held, "{leaves}");
        assert!(!result.succeeded, "{leaves}: {}", result.message);
        assert!(result.message.contains("IMG_1.xmp"), "{leaves}: {}", result.message);
        assert!(env.exists(XMP), "{leaves}");
        assert_eq!(env.entries().len(), lines, "{leaves}: nothing is journaled");
    }
}

#[test]
fn switched_off_retry_finishes_when_the_photo_is_in_the_bin_or_still_in_its_place() {
    for recycled_by_hand in [true, false] {
        let env = Env::new();
        let failed = if recycled_by_hand {
            photo_recycled_by_hand(&env)
        } else {
            env.raw_with_sidecars();
            failed_delete(&env, RAW)
        };

        let checked = check_switched_off(&env, &failed);
        let result = retry_switched_off(&env, &failed);

        assert_eq!(checked.verdict, RecoveryVerdict::CanRetry, "{recycled_by_hand}");
        assert!(!checked.sidecars_held);
        assert!(result.succeeded, "{recycled_by_hand}: {}", result.message);
        assert!(!env.exists(XMP) && !env.exists(ACR) && !env.exists(QUALIFIED));
    }
}

#[test]
fn switched_off_retry_leaves_a_sidecar_that_belongs_to_another_photo_now() {
    let env = Env::new();
    env.add(JPG_ALONE, "jpg");
    env.add(XMP, "rating");
    let failed = failed_delete(&env, JPG_ALONE);
    env.add(RAW, "a raw copied in since");

    let result = retry_switched_off(&env, &failed);

    assert!(result.succeeded, "{}", result.message);
    assert!(result.message.contains("IMG_1.xmp"), "{}", result.message);
    assert!(env.exists(XMP));
    assert_eq!(env.binned(), paths(&[JPG_ALONE]));
    assert_eq!(manifest(&env.last_entry()), [JPG_ALONE]);
}

/// The one difference for a line that C# writes too (a capture group with its listed sidecar, carrying off): a sidecar
/// whose photo left some other way than through the Recycle Bin is held.
#[test]
fn switched_off_retry_of_a_capture_group_line_holds_its_sidecar_only_when_a_photo_is_unaccounted_for() {
    for accounted_for in [true, false] {
        let env = Env::new();
        env.add(r"C:\shots\IMG_1.jpg", "jpg");
        env.add(RAW, "raw");
        env.add(XMP, "rating 1");
        refuse(&env, RAW);
        assert!(
            !env.plain_service()
                .execute_group(&delete_group(), &CancelToken::none())
                .succeeded
        );
        env.bin.set_send_hook(None);
        let failed = env.last_entry();
        if !accounted_for {
            env.disk.add_dir(r"C:\elsewhere");
            env.disk
                .move_file(Path::new(RAW), Path::new(AWAY))
                .expect("moved by hand");
        }

        let result = retry_switched_off(&env, &failed);

        assert_eq!(result.succeeded, accounted_for, "{}", result.message);
        assert_eq!(env.exists(XMP), !accounted_for);
    }
}
