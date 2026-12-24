//! Port of `PhotoReview.Platform.Windows/Shell/RecycleBinShell.cs` restore orchestration.
//!
//! Candidate selection and proof polling are independent from COM so tests can use fake sessions and a fake file
//! system. The Shell session is opened on a short-lived STA worker, keeping blocking enumeration and restore off the
//! caller (normally the UI) thread.
//!
//! Rust-only: [`restore_session`](crate::recycle_bin::RecycleBinRestoreBackend::restore_session) keeps one such worker
//! and its one enumeration for several restores, so undoing a batch does not list the whole bin once per file.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use pr_core::abstractions::{Log, NullLog, RestoreSession};
use pr_core::time::DateTimeUtc;

use crate::recycle_candidate::{self, RecycleCandidate};

/// One shell session. Dropping it releases the virtual Recycle Bin folder and enumerator references.
pub trait RecycleRestoreSession {
    /// Enumerates owned entry wrappers. On error, already-created wrappers are dropped by the implementation.
    fn entries(&mut self) -> io::Result<Vec<Box<dyn RecycleRestoreEntry>>>;
}

/// A single owned shell item. Its wrapper must release its COM reference in `Drop`.
pub trait RecycleRestoreEntry {
    /// Reads only the metadata used by the selector.
    fn candidate(&self) -> Result<Option<RecycleCandidate>, RecycleRestoreItemError>;

    /// Opens the item's context menu and invokes one restore route.
    fn invoke_restore(&self) -> io::Result<()>;
}

/// Failure category for reading one Shell item, matching C# `RecycleItemFailure.IsPerItem`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecycleRestoreItemFailureKind {
    Com,
    InvalidCast,
    Format,
    Other,
}

/// Metadata inspection failure. The first three kinds skip only this item; `Other` aborts the restore.
#[derive(Debug)]
pub struct RecycleRestoreItemError {
    pub kind: RecycleRestoreItemFailureKind,
    pub source: io::Error,
}

impl RecycleRestoreItemError {
    fn is_per_item(&self) -> bool {
        matches!(
            self.kind,
            RecycleRestoreItemFailureKind::Com
                | RecycleRestoreItemFailureKind::InvalidCast
                | RecycleRestoreItemFailureKind::Format
        )
    }
}

type SessionFactory = dyn Fn() -> io::Result<Option<Box<dyn RecycleRestoreSession>>> + Send + Sync;
type RestoreProof = dyn Fn(&Path, u64, DateTimeUtc) -> bool + Send + Sync;
type Pause = dyn Fn() + Send + Sync;

/// Upper bound the caller waits for the Shell worker. The C# `ShellStaRunner.Run` joins without limit; a hidden Shell
/// dialog (vanished original folder, name conflict) would then hang the caller forever. Here the caller gives up with
/// an error instead (see `restore_on_worker`). Generous so that a user who answers a real dialog is not cut off.
pub const SHELL_RESTORE_TIMEOUT: Duration = Duration::from_secs(120);

/// Upper bound the startup reconcile waits for ONE read-only Recycle Bin question; shorter than the restore bound
/// because nothing is waiting on a dialog and many pending entries may each ask. On timeout the entry stays Prepared.
pub const SHELL_CONTAINS_TIMEOUT: Duration = Duration::from_secs(20);

/// Shell restore backend used by `WindowsRecycleBin`.
pub struct WindowsRecycleBinRestoreBackend {
    shell: ShellSeams,
    restore_timeout: Duration,
}

/// What a Shell worker needs; each worker gets its own clone.
#[derive(Clone)]
struct ShellSeams {
    open_session: Arc<SessionFactory>,
    prove_restored: Arc<RestoreProof>,
    pause: Arc<Pause>,
    attempts: usize,
    log: Arc<dyn Log>,
}

/// One enumeration of the bin. It never leaves the thread that made it. The items are declared first so that they are
/// released before their session (which owns the COM apartment).
struct Listing {
    items: Vec<(RecycleCandidate, Box<dyn RecycleRestoreEntry>)>,
    _session: Box<dyn RecycleRestoreSession>,
}

impl Listing {
    /// The positions of the items that match the recorded file (C# `RecycleCandidateSelector.IsMatch`).
    fn matching<'a>(
        &'a self,
        path: &'a Path,
        expected_size: i64,
        expected_last_write_utc: DateTimeUtc,
    ) -> impl Iterator<Item = usize> + 'a {
        self.items
            .iter()
            .enumerate()
            .filter(move |(_, (candidate, _))| {
                recycle_candidate::is_match(candidate, path, expected_size, expected_last_write_utc)
            })
            .map(|(index, _)| index)
    }
}

impl ShellSeams {
    /// Opens a Shell session and reads every item once; `None`: there is no bin folder. A per-item Shell failure skips
    /// that item (logged); any other failure aborts with the error.
    fn list(&self) -> io::Result<Option<Listing>> {
        let Some(mut session) = (self.open_session)()? else {
            return Ok(None);
        };
        let mut items = Vec::new();
        for entry in session.entries()? {
            match entry.candidate() {
                Ok(Some(candidate)) => items.push((candidate, entry)),
                Ok(None) => {}
                Err(error) if error.is_per_item() => {
                    self.log
                        .error("Recycle Bin item inspection failed", Some(&error.source));
                }
                Err(error) => return Err(error.source),
            }
        }
        Ok(Some(Listing {
            items,
            _session: session,
        }))
    }

    /// Restores the item of `listing` that alone matches the recorded file, then proves it on the file system.
    fn restore_from(
        &self,
        listing: &mut Listing,
        path: &Path,
        expected_size: u64,
        expected_last_write_utc: DateTimeUtc,
    ) -> io::Result<bool> {
        let Ok(expected_size_i64) = i64::try_from(expected_size) else {
            return Ok(false);
        };
        let index = {
            let mut matches = listing.matching(path, expected_size_i64, expected_last_write_utc);
            let (Some(index), None) = (matches.next(), matches.next()) else {
                return Ok(false);
            };
            index
        };
        // Out of the listing before the call: an item is never invoked twice, whatever the Shell did with it.
        let (_, entry) = listing.items.remove(index);
        entry.invoke_restore()?;
        Ok(wait_for_restore_with(
            self.attempts,
            || (self.prove_restored)(path, expected_size, expected_last_write_utc),
            || (self.pause)(),
        ))
    }

    /// [`restore_from`](Self::restore_from) over the listing of a session, which the first request takes.
    fn restore_listed(&self, listing: &mut Option<Listing>, request: &RestoreRequest) -> io::Result<bool> {
        if listing.is_none() {
            *listing = self.list()?;
        }
        let Some(listing) = listing.as_mut() else {
            return Ok(false);
        };
        self.restore_from(
            listing,
            &request.path,
            request.expected_size,
            request.expected_last_write_utc,
        )
    }
}

/// What the worker of a restore session is asked.
struct RestoreRequest {
    path: PathBuf,
    expected_size: u64,
    expected_last_write_utc: DateTimeUtc,
    reply: mpsc::Sender<io::Result<bool>>,
}

/// The worker of a restore session: lists the bin at the first request and answers until the session is dropped.
fn serve_restores(shell: &ShellSeams, requests: mpsc::Receiver<RestoreRequest>) {
    let mut listing: Option<Listing> = None;
    for request in requests {
        let result = shell.restore_listed(&mut listing, &request);
        let _ = request.reply.send(result);
    }
}

/// The caller's end of a restore session. The first failure closes it; dropping it ends the worker.
struct ShellRestoreSession {
    requests: Option<mpsc::Sender<RestoreRequest>>,
    worker: Option<JoinHandle<()>>,
    timeout: Duration,
}

impl ShellRestoreSession {
    /// Ends an idle (or dead) worker and waits until it has released the Shell objects.
    fn close(&mut self) {
        self.requests = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    /// Leaves a worker that is stuck in a Shell call; it ends by itself if that call ever returns.
    fn abandon(&mut self) {
        self.requests = None;
        self.worker = None;
    }
}

impl RestoreSession for ShellRestoreSession {
    fn try_restore(&mut self, path: &Path, size: u64, last_write_utc: DateTimeUtc) -> io::Result<bool> {
        let Some(requests) = self.requests.as_ref() else {
            return Err(io::Error::other("the Recycle Bin restore session is closed"));
        };
        let (reply, answer) = mpsc::channel::<io::Result<bool>>();
        // A request that cannot be sent is dropped with its `reply`, so `answer` reports the dead worker.
        let _ = requests.send(RestoreRequest {
            path: path.to_owned(),
            expected_size: size,
            expected_last_write_utc: last_write_utc,
            reply,
        });
        match answer.recv_timeout(self.timeout) {
            Ok(Ok(restored)) => Ok(restored),
            Ok(Err(error)) => {
                self.close();
                Err(error)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.abandon();
                Err(restore_timed_out())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.close();
                Err(restore_panicked())
            }
        }
    }
}

impl Drop for ShellRestoreSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// Never `Ok(true)`: nothing is known about the outcome. The undo flow then proves by the file system, and an item the
/// Shell restores late shows up as "target exists" on a retry.
fn restore_timed_out() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "Recycle Bin restore has not completed (the Shell may be waiting on a hidden dialog); the file may still be restored later",
    )
}

fn restore_panicked() -> io::Error {
    io::Error::other("Recycle Bin restore worker panicked")
}

impl std::fmt::Debug for WindowsRecycleBinRestoreBackend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("WindowsRecycleBinRestoreBackend")
    }
}

impl Default for WindowsRecycleBinRestoreBackend {
    fn default() -> Self {
        Self::new(Arc::new(NullLog))
    }
}

impl WindowsRecycleBinRestoreBackend {
    /// Creates the production backend. Native COM is unavailable on non-Windows targets.
    pub fn new(log: Arc<dyn Log>) -> Self {
        Self::with_adapters(
            open_native_session,
            native_restore_proof,
            || std::thread::sleep(std::time::Duration::from_millis(60)),
            30,
            log,
        )
    }

    /// Creates a backend with fakeable session, proof, and pause seams.
    ///
    /// `attempts` is the count of checks before the final check. Production uses the C# limit of 30 checks, 60 ms
    /// apart; tests should use a short count and a no-op pause.
    pub fn with_adapters(
        open_session: impl Fn() -> io::Result<Option<Box<dyn RecycleRestoreSession>>> + Send + Sync + 'static,
        prove_restored: impl Fn(&Path, u64, DateTimeUtc) -> bool + Send + Sync + 'static,
        pause: impl Fn() + Send + Sync + 'static,
        attempts: usize,
        log: Arc<dyn Log>,
    ) -> Self {
        Self {
            shell: ShellSeams {
                open_session: Arc::new(open_session),
                prove_restored: Arc::new(prove_restored),
                pause: Arc::new(pause),
                attempts,
                log,
            },
            restore_timeout: SHELL_RESTORE_TIMEOUT,
        }
    }

    /// Replaces the bound on waiting for the Shell worker (tests use a few milliseconds).
    #[must_use]
    pub fn with_restore_timeout(mut self, timeout: Duration) -> Self {
        self.restore_timeout = timeout;
        self
    }

    fn restore_on_worker(
        &self,
        original_path: &Path,
        expected_size: u64,
        expected_last_write_utc: DateTimeUtc,
    ) -> io::Result<bool> {
        if i64::try_from(expected_size).is_err() {
            return Ok(false);
        }
        let shell = self.shell.clone();
        let path = original_path.to_owned();
        let (sender, receiver) = mpsc::channel::<io::Result<bool>>();
        // The worker is intentionally detached: a Shell call stuck in a dialog cannot be cancelled, and the caller must
        // not wait for it forever. If it finishes later its result is dropped (`send` fails on the closed channel).
        std::thread::Builder::new()
            .name("PhotoReviewRs-RestoreShell".to_owned())
            .spawn(move || {
                let result = (move || -> io::Result<bool> {
                    let Some(mut listing) = shell.list()? else {
                        return Ok(false);
                    };
                    shell.restore_from(&mut listing, &path, expected_size, expected_last_write_utc)
                })();
                let _ = sender.send(result);
            })?;
        match receiver.recv_timeout(self.restore_timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(restore_timed_out()),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(restore_panicked()),
        }
    }

    /// Read-only. True when at least one Recycle Bin item matches the recorded path, size and write time. Runs on
    /// the same kind of detached Shell worker as the restore, with the same bound on waiting; no item is touched.
    fn contains_on_worker(
        &self,
        original_path: &Path,
        expected_size: u64,
        expected_last_write_utc: DateTimeUtc,
    ) -> io::Result<bool> {
        let Ok(expected_size_i64) = i64::try_from(expected_size) else {
            return Ok(false);
        };
        let shell = self.shell.clone();
        let path = original_path.to_owned();
        let (sender, receiver) = mpsc::channel::<io::Result<bool>>();
        std::thread::Builder::new()
            .name("PhotoReviewRs-RecycleContains".to_owned())
            .spawn(move || {
                let result = (move || -> io::Result<bool> {
                    let Some(listing) = shell.list()? else {
                        // No Recycle Bin folder to ask: nothing can be confirmed (an answer "no" would be a guess).
                        return Err(io::Error::other("the Recycle Bin could not be opened"));
                    };
                    let found = listing
                        .matching(&path, expected_size_i64, expected_last_write_utc)
                        .next()
                        .is_some();
                    Ok(found)
                })();
                let _ = sender.send(result);
            })?;
        match receiver.recv_timeout(self.restore_timeout.min(SHELL_CONTAINS_TIMEOUT)) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Recycle Bin query has not completed (the Shell may be busy)",
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::other("Recycle Bin query worker panicked")),
        }
    }
}

impl crate::recycle_bin::RecycleBinRestoreBackend for WindowsRecycleBinRestoreBackend {
    fn try_restore(
        &self,
        original_path: &Path,
        expected_size: u64,
        expected_last_write_utc: DateTimeUtc,
    ) -> io::Result<bool> {
        self.restore_on_worker(original_path, expected_size, expected_last_write_utc)
    }

    fn contains(
        &self,
        original_path: &Path,
        expected_size: u64,
        expected_last_write_utc: DateTimeUtc,
    ) -> io::Result<bool> {
        self.contains_on_worker(original_path, expected_size, expected_last_write_utc)
    }

    fn restore_session(&self) -> Option<Box<dyn RestoreSession>> {
        let shell = self.shell.clone();
        let (requests, received) = mpsc::channel::<RestoreRequest>();
        let spawned = std::thread::Builder::new()
            .name("PhotoReviewRs-RestoreShell".to_owned())
            .spawn(move || serve_restores(&shell, received));
        match spawned {
            Ok(worker) => Some(Box::new(ShellRestoreSession {
                requests: Some(requests),
                worker: Some(worker),
                timeout: self.restore_timeout,
            })),
            // Each restore then opens its own worker, and reports its own failure.
            Err(error) => {
                self.shell
                    .log
                    .error("Recycle Bin restore session could not start", Some(&error));
                None
            }
        }
    }
}

/// C# `WaitForRestore`: `attempts` checks, one pause after each miss, then a final check.
pub fn wait_for_restore_with(attempts: usize, mut proof: impl FnMut() -> bool, mut pause: impl FnMut()) -> bool {
    for _ in 0..attempts {
        if proof() {
            return true;
        }
        pause();
    }
    proof()
}

fn native_restore_proof(path: &Path, expected_size: u64, expected_write: DateTimeUtc) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    let Some(actual_write) = metadata.modified().ok().and_then(DateTimeUtc::from_system_time) else {
        return false;
    };
    is_expected_restore_file(metadata.len(), actual_write, expected_size, expected_write)
}

fn is_expected_restore_file(
    actual_size: u64,
    actual_write: DateTimeUtc,
    expected_size: u64,
    expected_write: DateTimeUtc,
) -> bool {
    actual_size == expected_size && actual_write == expected_write
}

#[cfg(windows)]
fn open_native_session() -> io::Result<Option<Box<dyn RecycleRestoreSession>>> {
    crate::recycle_bin_shell::open_session()
}

#[cfg(not(windows))]
fn open_native_session() -> io::Result<Option<Box<dyn RecycleRestoreSession>>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Windows Shell Recycle Bin restore is available only on Windows",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recycle_bin::RecycleBinRestoreBackend;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn stamp() -> DateTimeUtc {
        DateTimeUtc::from_ticks(638_000_000_000_000_000).expect("test timestamp is in range")
    }

    fn candidate(name: &str) -> RecycleCandidate {
        RecycleCandidate::new(Some(r"C:\photos".to_owned()), Some(name.to_owned()), 123, stamp(), None)
    }

    struct FakeEntry {
        metadata: Result<Option<RecycleCandidate>, RecycleRestoreItemError>,
        invokes: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
        invoke_error: bool,
    }

    impl RecycleRestoreEntry for FakeEntry {
        fn candidate(&self) -> Result<Option<RecycleCandidate>, RecycleRestoreItemError> {
            match &self.metadata {
                Ok(value) => Ok(value.clone()),
                Err(error) => Err(RecycleRestoreItemError {
                    kind: error.kind,
                    source: io::Error::new(error.source.kind(), error.source.to_string()),
                }),
            }
        }

        fn invoke_restore(&self) -> io::Result<()> {
            self.invokes.fetch_add(1, Ordering::SeqCst);
            if self.invoke_error {
                Err(io::Error::other("fake invocation failed"))
            } else {
                Ok(())
            }
        }
    }

    impl Drop for FakeEntry {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Clone)]
    struct FakeEntrySpec {
        metadata: Result<Option<RecycleCandidate>, (RecycleRestoreItemFailureKind, io::ErrorKind, String)>,
        invokes: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
        invoke_error: bool,
    }

    impl FakeEntrySpec {
        fn from_metadata(
            metadata: Result<Option<RecycleCandidate>, RecycleRestoreItemError>,
            invokes: Arc<AtomicUsize>,
            drops: Arc<AtomicUsize>,
        ) -> Self {
            Self {
                metadata: metadata.map_err(|error| (error.kind, error.source.kind(), error.source.to_string())),
                invokes,
                drops,
                invoke_error: false,
            }
        }

        fn build(&self) -> Box<dyn RecycleRestoreEntry> {
            let metadata = self
                .metadata
                .clone()
                .map_err(|(kind, error_kind, message)| RecycleRestoreItemError {
                    kind,
                    source: io::Error::new(error_kind, message),
                });
            Box::new(FakeEntry {
                metadata,
                invokes: Arc::clone(&self.invokes),
                drops: Arc::clone(&self.drops),
                invoke_error: self.invoke_error,
            })
        }
    }

    struct FakeSession {
        entries: Option<Vec<Box<dyn RecycleRestoreEntry>>>,
        drops: Arc<AtomicUsize>,
    }

    impl RecycleRestoreSession for FakeSession {
        fn entries(&mut self) -> io::Result<Vec<Box<dyn RecycleRestoreEntry>>> {
            self.entries
                .take()
                .ok_or_else(|| io::Error::other("entries already consumed"))
        }
    }

    impl Drop for FakeSession {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn backend(
        entries: Vec<FakeEntrySpec>,
        proof: bool,
        opened: Arc<AtomicUsize>,
        session_drops: Arc<AtomicUsize>,
    ) -> WindowsRecycleBinRestoreBackend {
        WindowsRecycleBinRestoreBackend::with_adapters(
            move || {
                opened.fetch_add(1, Ordering::SeqCst);
                Ok(Some(Box::new(FakeSession {
                    entries: Some(entries.iter().map(FakeEntrySpec::build).collect()),
                    drops: Arc::clone(&session_drops),
                })))
            },
            move |_, _, _| proof,
            || {},
            2,
            Arc::new(NullLog),
        )
    }

    fn restore(backend: &WindowsRecycleBinRestoreBackend) -> io::Result<bool> {
        backend.try_restore(Path::new(r"C:\photos\photo.jpg"), 123, stamp())
    }

    fn contains(backend: &WindowsRecycleBinRestoreBackend) -> io::Result<bool> {
        backend.contains(Path::new(r"C:\photos\photo.jpg"), 123, stamp())
    }

    #[test]
    fn contains_is_true_for_a_matching_item_and_never_restores_or_invokes() {
        // Read-only; every wrapper and the session are released.
        let invokes = Arc::new(AtomicUsize::new(0));
        let entry_drops = Arc::new(AtomicUsize::new(0));
        let session_drops = Arc::new(AtomicUsize::new(0));
        let entries = vec![
            FakeEntrySpec::from_metadata(
                Ok(Some(candidate("other.jpg"))),
                Arc::clone(&invokes),
                Arc::clone(&entry_drops),
            ),
            FakeEntrySpec::from_metadata(
                Ok(Some(candidate("photo.jpg"))),
                Arc::clone(&invokes),
                Arc::clone(&entry_drops),
            ),
        ];
        let backend = backend(entries, true, Arc::new(AtomicUsize::new(0)), Arc::clone(&session_drops));

        assert!(contains(&backend).expect("answered"));
        assert_eq!(invokes.load(Ordering::SeqCst), 0);
        assert_eq!(entry_drops.load(Ordering::SeqCst), 2);
        assert_eq!(session_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn contains_is_false_when_no_item_matches() {
        let invokes = Arc::new(AtomicUsize::new(0));
        let entries = vec![FakeEntrySpec::from_metadata(
            Ok(Some(candidate("other.jpg"))),
            Arc::clone(&invokes),
            Arc::new(AtomicUsize::new(0)),
        )];
        let backend = backend(
            entries,
            true,
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );

        assert!(!contains(&backend).expect("answered"));
    }

    #[test]
    fn contains_errors_when_the_bin_cannot_be_enumerated_or_opened() {
        // INV-5: an unanswerable bin is an error, never `false`.
        let failing = WindowsRecycleBinRestoreBackend::with_adapters(
            || Err(io::Error::other("shell down")),
            |_, _, _| true,
            || {},
            1,
            Arc::new(NullLog),
        );
        assert_eq!(contains(&failing).unwrap_err().to_string(), "shell down");

        let no_session =
            WindowsRecycleBinRestoreBackend::with_adapters(|| Ok(None), |_, _, _| true, || {}, 1, Arc::new(NullLog));
        assert!(contains(&no_session).is_err());

        let aborting = vec![FakeEntrySpec::from_metadata(
            Err(RecycleRestoreItemError {
                kind: RecycleRestoreItemFailureKind::Other,
                source: io::Error::other("unrelated failure"),
            }),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        )];
        let backend = backend(
            aborting,
            true,
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        assert_eq!(contains(&backend).unwrap_err().to_string(), "unrelated failure");
    }

    #[test]
    fn wait_for_restore_uses_bounded_checks_and_final_check() {
        let mut checks = 0;
        let mut pauses = 0;
        let restored = wait_for_restore_with(
            3,
            || {
                checks += 1;
                checks == 4
            },
            || pauses += 1,
        );
        assert!(restored);
        assert_eq!(checks, 4);
        assert_eq!(pauses, 3);
    }

    #[test]
    fn wait_for_restore_returns_false_after_final_bounded_check() {
        let mut checks = 0;
        let mut pauses = 0;
        assert!(!wait_for_restore_with(
            2,
            || {
                checks += 1;
                false
            },
            || pauses += 1
        ));
        assert_eq!(checks, 3);
        assert_eq!(pauses, 2);
    }

    #[test]
    fn wait_for_restore_does_not_pause_after_success() {
        let mut pauses = 0;
        assert!(wait_for_restore_with(30, || true, || pauses += 1));
        assert_eq!(pauses, 0);
    }

    #[test]
    fn restore_proof_requires_both_exact_size_and_utc_write_time() {
        assert!(is_expected_restore_file(123, stamp(), 123, stamp()));
        assert!(!is_expected_restore_file(122, stamp(), 123, stamp()));
        assert!(!is_expected_restore_file(
            123,
            DateTimeUtc::from_ticks(stamp().ticks() + 1).unwrap(),
            123,
            stamp()
        ));
    }

    #[test]
    fn restore_that_never_proves_returns_false_after_polling_with_the_recorded_identity() {
        // The Shell verb succeeded but the file never shows up: poll the proof (2 attempts + final), then `false`.
        let invokes = Arc::new(AtomicUsize::new(0));
        let entry_drops = Arc::new(AtomicUsize::new(0));
        let session_drops = Arc::new(AtomicUsize::new(0));
        let proofs = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&proofs);
        let spec = FakeEntrySpec::from_metadata(
            Ok(Some(candidate("photo.jpg"))),
            Arc::clone(&invokes),
            Arc::clone(&entry_drops),
        );
        let drops = Arc::clone(&session_drops);
        let backend = WindowsRecycleBinRestoreBackend::with_adapters(
            move || {
                Ok(Some(Box::new(FakeSession {
                    entries: Some(vec![spec.build()]),
                    drops: Arc::clone(&drops),
                })))
            },
            move |path, size, write| {
                seen.lock().expect("proof lock").push((path.to_owned(), size, write));
                false
            },
            || {},
            2,
            Arc::new(NullLog),
        );

        assert!(!restore(&backend).expect("an unproven restore is not an error"));
        assert_eq!(invokes.load(Ordering::SeqCst), 1);
        let expected = (std::path::PathBuf::from(r"C:\photos\photo.jpg"), 123, stamp());
        assert_eq!(*proofs.lock().expect("proof lock"), vec![expected; 3]);
        assert_eq!(entry_drops.load(Ordering::SeqCst), 1);
        assert_eq!(session_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn native_restore_proof_reads_the_size_and_last_write_time_of_the_real_file() {
        // Temp file only: no Shell, no Recycle Bin.
        let root = pr_test_support::TempRoot::new("restore-proof");
        let path = root.join("photo.jpg");
        std::fs::write(&path, b"12345").expect("write");
        // A fixed old time with a sub-second part, so it differs from the creation and access times.
        let modified = std::time::UNIX_EPOCH + Duration::new(1_600_000_000, 123_456_700);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open")
            .set_modified(modified)
            .expect("set mtime");
        let written = DateTimeUtc::from_system_time(modified).expect("in range");
        let second_later = DateTimeUtc::from_ticks(written.ticks() + 10_000_000).expect("in range");

        assert!(native_restore_proof(&path, 5, written));
        assert!(!native_restore_proof(&path, 4, written));
        assert!(!native_restore_proof(&path, 5, second_later));
        assert!(!native_restore_proof(&root.join("missing.jpg"), 5, written));
    }

    #[test]
    fn one_matching_candidate_invokes_once_and_disposes_all_wrappers() {
        let invokes = Arc::new(AtomicUsize::new(0));
        let entry_drops = Arc::new(AtomicUsize::new(0));
        let session_drops = Arc::new(AtomicUsize::new(0));
        let opened = Arc::new(AtomicUsize::new(0));
        let entries = vec![
            FakeEntrySpec::from_metadata(
                Ok(Some(candidate("photo.jpg"))),
                Arc::clone(&invokes),
                Arc::clone(&entry_drops),
            ),
            FakeEntrySpec::from_metadata(
                Ok(Some(candidate("other.jpg"))),
                Arc::clone(&invokes),
                Arc::clone(&entry_drops),
            ),
        ];
        let backend = backend(entries, true, Arc::clone(&opened), Arc::clone(&session_drops));
        assert!(restore(&backend).expect("single candidate restores"));
        assert_eq!(invokes.load(Ordering::SeqCst), 1);
        assert_eq!(opened.load(Ordering::SeqCst), 1);
        assert_eq!(entry_drops.load(Ordering::SeqCst), 2);
        assert_eq!(session_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn no_candidate_does_not_invoke_and_disposes_session_and_item() {
        let invokes = Arc::new(AtomicUsize::new(0));
        let entry_drops = Arc::new(AtomicUsize::new(0));
        let session_drops = Arc::new(AtomicUsize::new(0));
        let backend = backend(
            vec![FakeEntrySpec::from_metadata(
                Ok(None),
                Arc::clone(&invokes),
                Arc::clone(&entry_drops),
            )],
            true,
            Arc::new(AtomicUsize::new(0)),
            Arc::clone(&session_drops),
        );
        assert!(!restore(&backend).expect("no match is a normal refusal"));
        assert_eq!(invokes.load(Ordering::SeqCst), 0);
        assert_eq!(entry_drops.load(Ordering::SeqCst), 1);
        assert_eq!(session_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn ambiguous_candidates_do_not_invoke_and_dispose_both_items() {
        let invokes = Arc::new(AtomicUsize::new(0));
        let entry_drops = Arc::new(AtomicUsize::new(0));
        let backend = backend(
            vec![
                FakeEntrySpec::from_metadata(
                    Ok(Some(candidate("photo.jpg"))),
                    Arc::clone(&invokes),
                    Arc::clone(&entry_drops),
                ),
                FakeEntrySpec::from_metadata(
                    Ok(Some(candidate("photo.jpg"))),
                    Arc::clone(&invokes),
                    Arc::clone(&entry_drops),
                ),
            ],
            true,
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        assert!(!restore(&backend).expect("ambiguous match is a normal refusal"));
        assert_eq!(invokes.load(Ordering::SeqCst), 0);
        assert_eq!(entry_drops.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn per_item_metadata_failure_is_skipped_before_unique_restore() {
        let invokes = Arc::new(AtomicUsize::new(0));
        let entry_drops = Arc::new(AtomicUsize::new(0));
        let skipped = FakeEntrySpec::from_metadata(
            Err(RecycleRestoreItemError {
                kind: RecycleRestoreItemFailureKind::Com,
                source: io::Error::other("one item has unavailable metadata"),
            }),
            Arc::clone(&invokes),
            Arc::clone(&entry_drops),
        );
        let matched = FakeEntrySpec::from_metadata(
            Ok(Some(candidate("photo.jpg"))),
            Arc::clone(&invokes),
            Arc::clone(&entry_drops),
        );
        let backend = backend(
            vec![skipped, matched],
            true,
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        assert!(restore(&backend).expect("one readable item uniquely matches"));
        assert_eq!(invokes.load(Ordering::SeqCst), 1);
        assert_eq!(entry_drops.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn unrelated_metadata_failure_propagates_and_disposes_everything() {
        let invokes = Arc::new(AtomicUsize::new(0));
        let entry_drops = Arc::new(AtomicUsize::new(0));
        let session_drops = Arc::new(AtomicUsize::new(0));
        let backend = backend(
            vec![FakeEntrySpec::from_metadata(
                Err(RecycleRestoreItemError {
                    kind: RecycleRestoreItemFailureKind::Other,
                    source: io::Error::other("unexpected metadata failure"),
                }),
                Arc::clone(&invokes),
                Arc::clone(&entry_drops),
            )],
            true,
            Arc::new(AtomicUsize::new(0)),
            Arc::clone(&session_drops),
        );
        let error = restore(&backend).expect_err("unrelated metadata failure propagates");
        assert_eq!(error.to_string(), "unexpected metadata failure");
        assert_eq!(invokes.load(Ordering::SeqCst), 0);
        assert_eq!(entry_drops.load(Ordering::SeqCst), 1);
        assert_eq!(session_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn failed_invocation_propagates_without_retrying_another_route() {
        let invokes = Arc::new(AtomicUsize::new(0));
        let entry_drops = Arc::new(AtomicUsize::new(0));
        let session_drops = Arc::new(AtomicUsize::new(0));
        let entry = FakeEntrySpec {
            metadata: Ok(Some(candidate("photo.jpg"))),
            invokes: Arc::clone(&invokes),
            drops: Arc::clone(&entry_drops),
            invoke_error: true,
        };
        let backend = backend(
            vec![entry],
            true,
            Arc::new(AtomicUsize::new(0)),
            Arc::clone(&session_drops),
        );
        assert_eq!(
            restore(&backend).expect_err("verb failure propagates").to_string(),
            "fake invocation failed"
        );
        assert_eq!(invokes.load(Ordering::SeqCst), 1);
        assert_eq!(entry_drops.load(Ordering::SeqCst), 1);
        assert_eq!(session_drops.load(Ordering::SeqCst), 1);
    }

    fn named(name: &str, invokes: &Arc<AtomicUsize>, drops: &Arc<AtomicUsize>) -> FakeEntrySpec {
        FakeEntrySpec::from_metadata(Ok(Some(candidate(name))), Arc::clone(invokes), Arc::clone(drops))
    }

    fn session(backend: &WindowsRecycleBinRestoreBackend) -> Box<dyn RestoreSession> {
        backend.restore_session().expect("a session")
    }

    fn ask(session: &mut dyn RestoreSession, name: &str) -> io::Result<bool> {
        session.try_restore(&Path::new(r"C:\photos").join(name), 123, stamp())
    }

    #[test]
    fn session_lists_the_bin_once_for_many_restores_and_releases_it_when_dropped() {
        // FakeSession hands out its entries once: a second listing would fail.
        let invokes = Arc::new(AtomicUsize::new(0));
        let entry_drops = Arc::new(AtomicUsize::new(0));
        let session_drops = Arc::new(AtomicUsize::new(0));
        let opened = Arc::new(AtomicUsize::new(0));
        let entries = ["a.jpg", "b.jpg", "other.jpg"]
            .map(|name| named(name, &invokes, &entry_drops))
            .to_vec();
        let backend = backend(entries, true, Arc::clone(&opened), Arc::clone(&session_drops));
        let mut session = session(&backend);

        assert!(ask(session.as_mut(), "a.jpg").expect("restored"));
        assert!(ask(session.as_mut(), "b.jpg").expect("restored"));
        assert!(!ask(session.as_mut(), "missing.jpg").expect("not in the bin"));
        assert_eq!(opened.load(Ordering::SeqCst), 1);
        assert_eq!(invokes.load(Ordering::SeqCst), 2);
        assert_eq!(entry_drops.load(Ordering::SeqCst), 2);
        assert_eq!(session_drops.load(Ordering::SeqCst), 0);

        drop(session);
        // No wait: dropping joins the worker.
        assert_eq!(entry_drops.load(Ordering::SeqCst), 3);
        assert_eq!(session_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn session_that_is_never_asked_does_not_open_the_bin() {
        let opened = Arc::new(AtomicUsize::new(0));
        let backend = backend(Vec::new(), true, Arc::clone(&opened), Arc::new(AtomicUsize::new(0)));

        drop(session(&backend));

        assert_eq!(opened.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn session_never_invokes_an_item_twice() {
        let invokes = Arc::new(AtomicUsize::new(0));
        let entries = vec![named("a.jpg", &invokes, &Arc::new(AtomicUsize::new(0)))];
        let backend = backend(
            entries,
            false,
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        let mut session = session(&backend);

        assert!(!ask(session.as_mut(), "a.jpg").expect("unproven is not an error"));
        assert!(!ask(session.as_mut(), "a.jpg").expect("gone from the listing"));
        assert_eq!(invokes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn session_needs_exactly_one_match_and_stays_usable() {
        let invokes = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let entries = ["a.jpg", "a.jpg", "b.jpg"]
            .map(|name| named(name, &invokes, &drops))
            .to_vec();
        let backend = backend(
            entries,
            true,
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        let mut session = session(&backend);

        assert!(!ask(session.as_mut(), "a.jpg").expect("ambiguous"));
        assert_eq!(invokes.load(Ordering::SeqCst), 0);
        assert!(ask(session.as_mut(), "b.jpg").expect("unique"));
        assert_eq!(invokes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn session_failed_restore_fails_that_item_and_closes_the_session() {
        let invokes = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let session_drops = Arc::new(AtomicUsize::new(0));
        let failing = FakeEntrySpec {
            invoke_error: true,
            ..named("a.jpg", &invokes, &drops)
        };
        let backend = backend(
            vec![failing, named("b.jpg", &invokes, &drops)],
            true,
            Arc::new(AtomicUsize::new(0)),
            Arc::clone(&session_drops),
        );
        let mut session = session(&backend);

        assert_eq!(
            ask(session.as_mut(), "a.jpg").expect_err("verb failure").to_string(),
            "fake invocation failed"
        );
        assert_eq!(session_drops.load(Ordering::SeqCst), 1, "closed at once");
        assert_eq!(drops.load(Ordering::SeqCst), 2);
        assert!(ask(session.as_mut(), "b.jpg").is_err());
        assert_eq!(invokes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn session_listing_failure_is_an_error_and_is_not_retried() {
        let opened = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&opened);
        let backend = WindowsRecycleBinRestoreBackend::with_adapters(
            move || {
                count.fetch_add(1, Ordering::SeqCst);
                Err(io::Error::other("shell down"))
            },
            |_, _, _| true,
            || {},
            1,
            Arc::new(NullLog),
        );
        let mut session = session(&backend);

        assert_eq!(
            ask(session.as_mut(), "a.jpg").expect_err("error").to_string(),
            "shell down"
        );
        assert!(ask(session.as_mut(), "a.jpg").is_err());
        assert_eq!(opened.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn session_stuck_in_shell_times_out_and_dropping_it_does_not_wait() {
        let (release, gate) = mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(gate);
        let backend = WindowsRecycleBinRestoreBackend::with_adapters(
            move || {
                let _ = gate.lock().expect("gate lock").recv();
                Ok(None)
            },
            |_, _, _| true,
            || {},
            1,
            Arc::new(NullLog),
        )
        .with_restore_timeout(Duration::from_millis(50));
        let mut session = session(&backend);

        let error = ask(session.as_mut(), "a.jpg").expect_err("a stuck Shell must not report success or 'not found'");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(ask(session.as_mut(), "a.jpg").is_err());
        drop(session);
        let _ = release.send(()); // lets the detached worker end
    }

    #[test]
    fn session_worker_panic_is_an_error() {
        let backend = WindowsRecycleBinRestoreBackend::with_adapters(
            || panic!("fake shell panic"),
            |_, _, _| true,
            || {},
            1,
            Arc::new(NullLog),
        );
        let mut session = session(&backend);

        let error = ask(session.as_mut(), "a.jpg").expect_err("panic is an error");
        assert!(error.to_string().contains("panicked"));
    }
}
