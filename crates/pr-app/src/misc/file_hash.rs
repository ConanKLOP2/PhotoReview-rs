//! Port of `PhotoReview.App.Shared/FileHashService.cs` (C# `IFileHasher`, `FileHashService`): content-hash lookup for the duplicate check and Compare.
//! SHA-256 as upper-case hex, a 16 MiB LRU keyed by path (OrdinalIgnoreCase), one shared computation per path, and a post-hash check that rejects a file that changed while it was read.
//! `FileHasher::get` BLOCKS the calling thread: call it from a worker thread, never the UI thread. OS access is injected (`FileSystem`, `SourceReader`, `SourceBytesCache`).

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use pr_core::abstractions::{FileSystem, PhysicalSourceReader, SourceReadPriority, SourceReader};
use pr_core::caching::lru::{BoundedLruCache, InvalidCapacity};
use pr_core::catalog::types::is_raw_path;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::PathError;
use pr_core::text::ignore_case_key;
use pr_core::time::DateTimeUtc;
use pr_imaging::cache::source_bytes::{SourceBytesCache, SourceBytesError};
use pr_imaging::decoder_traits::UserText;

/// C# `new BoundedLruCache<string, HashEntry>(16L * 1024 * 1024, ...)`: the byte budget of the hash cache.
pub const HASH_CACHE_CAPACITY_BYTES: i64 = 16 * 1024 * 1024;

/// C# `new FileStream(path, ..., 1024 * 1024, ...)`: the streamed read buffer, also the chunk size for cancellation checks.
pub const HASH_STREAM_BUFFER_BYTES: usize = 1024 * 1024;

/// How often a caller waiting for a shared computation looks at its own cancel token (`CancelToken` has no callback).
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// C# `IFileHasher`: the seam the duplicate check uses so tests can block or cancel a hash deterministically.
/// Blocking (see the module doc); the consumers (`DuplicateCleanupController`, `CompareViewModel`) take `&dyn FileHasher`.
pub trait FileHasher: Send + Sync {
    /// The upper-case hex SHA-256 of the file at `path` (64 characters). Errors: [`FileHashError::Canceled`] when `cancel` is
    /// set before the hash is published; the file errors otherwise.
    fn get(&self, path: &Path, cancel: &CancelToken) -> Result<String, FileHashError>;
}

/// The localized sentence of the one error this service raises with UI text (`err.io.fileChangedWhileHashing`,
/// "The file changed while its hash was being computed: {path}"). The App supplies the catalog-backed implementation; the default is
/// [`EnglishFileHashTexts`] (C# `UserFacingError.Localized(..., () => Tr.ErrIoFileChangedWhileHashing(path))`).
pub trait FileHashTexts: Send + Sync {
    fn file_changed_while_hashing(&self, path: &str) -> String;
}

/// The built-in English catalog text, as `assets/languages/en.json` renders it.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnglishFileHashTexts;

impl FileHashTexts for EnglishFileHashTexts {
    fn file_changed_while_hashing(&self, path: &str) -> String {
        format!("The file changed while its hash was being computed: {path}")
    }
}

/// Errors of [`FileHasher::get`]. `Clone` because one shared computation hands its error to every caller that waited on it.
/// `Debug` is written by hand because [`UserText`] is a closure.
#[derive(Clone)]
pub enum FileHashError {
    /// C# `OperationCanceledException` from the caller's token (or from a computation whose last waiter left).
    Canceled,
    /// C# `Path.GetFullPath` rejected the path (`ArgumentException` or `PathTooLongException`).
    Path(PathError),
    /// The file is missing or cannot be read (C# `FileNotFoundException`, `IOException`, `UnauthorizedAccessException`).
    Io(Arc<io::Error>),
    /// The whole-file byte cache failed (C# exception from `SourceBytesCache.GetOrRead`); carries its own UI text when it has one.
    Source(SourceBytesError),
    /// C# `IOException` from `CompleteIfUnchanged`: the length or last write time changed while hashing. `user_text` renders
    /// `file_changed_while_hashing` in the language current when it is displayed.
    ChangedWhileHashing { path: String, user_text: UserText },
}

impl fmt::Debug for FileHashError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Canceled => f.write_str("operation canceled"),
            Self::Path(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "{e}"),
            Self::Source(e) => write!(f, "{e}"),
            Self::ChangedWhileHashing { path, .. } => {
                write!(f, "The file changed while its hash was being computed: {path}")
            }
        }
    }
}

impl fmt::Display for FileHashError {
    /// English text for logs. The UI uses [`FileHashError::describe`].
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for FileHashError {}

impl FileHashError {
    /// C# `UserFacingError.IsLocalized(ex)`: true for [`FileHashError::ChangedWhileHashing`] and for a [`FileHashError::Source`] that
    /// carries UI text.
    pub fn is_localized(&self) -> bool {
        match self {
            Self::ChangedWhileHashing { .. } => true,
            Self::Source(e) => e.is_localized(),
            _ => false,
        }
    }

    /// The UI sentence for this error when it has one (see [`FileHashError::is_localized`]); `None` otherwise.
    pub fn user_text(&self) -> Option<UserText> {
        match self {
            Self::ChangedWhileHashing { user_text, .. } => Some(user_text.clone()),
            Self::Source(e) => e.user_text(),
            _ => None,
        }
    }

    /// C# `UserFacingError.Describe(ex)`: the localized sentence when there is one, else the English [`Display`](fmt::Display) text.
    pub fn describe(&self) -> String {
        match self.user_text() {
            Some(t) => t(),
            None => self.to_string(),
        }
    }
}

/// One incremental SHA-256 computation, started by a [`Sha256Provider`]. It stays on the thread that created it.
pub trait Sha256Stream {
    /// Appends `data` to the message. Chunk boundaries do not change the digest.
    fn update(&mut self, data: &[u8]) -> io::Result<()>;
    /// The digest of everything appended.
    fn finish(self: Box<Self>) -> io::Result<[u8; 32]>;
}

/// The SHA-256 implementation used for file contents. The shell injects the operating system one
/// (`pr_platform_win::cng_sha256::CngSha256Provider`, Windows CNG as in C# `SHA256`); the default is the portable
/// [`PortableSha256Provider`]. Every implementation must produce the same digests.
pub trait Sha256Provider: Send + Sync {
    /// Starts a new, empty computation.
    fn start(&self) -> io::Result<Box<dyn Sha256Stream>>;
}

/// [`Sha256Provider`] over `pr_core::session::store::Sha256` (no OS calls, never fails).
#[derive(Debug, Clone, Copy, Default)]
pub struct PortableSha256Provider;

impl Sha256Provider for PortableSha256Provider {
    fn start(&self) -> io::Result<Box<dyn Sha256Stream>> {
        Ok(Box::new(pr_core::session::store::Sha256::new()))
    }
}

impl Sha256Stream for pr_core::session::store::Sha256 {
    fn update(&mut self, data: &[u8]) -> io::Result<()> {
        pr_core::session::store::Sha256::update(self, data);
        Ok(())
    }

    fn finish(self: Box<Self>) -> io::Result<[u8; 32]> {
        Ok((*self).finalize())
    }
}

/// C# `FileHashService.HashEntry` (`private sealed record`): what the cache keeps for one path. `path` is the full path the
/// entry was computed for (C# `Path`); the key of the cache is `ignore_case_key(path)`.
#[derive(Debug, Clone)]
struct HashEntry {
    path: String,
    length: u64,
    last_write_utc: DateTimeUtc,
    hash: String,
}

/// C# `FileHashService.InFlight` (`private sealed class : IDisposable`): one shared computation for a path.
/// `state` holds the waiter count and the result, `done` wakes every waiter, `cancel` is the computation's token (cancelled
/// only when its last waiter has left, C# `CancelQuietly`).
struct InFlight {
    state: Mutex<InFlightState>,
    done: Condvar,
    cancel: CancelToken,
}

struct InFlightState {
    /// C# `Waiters` (`Interlocked` counter): callers currently waiting on this computation.
    waiters: usize,
    /// The owner thread has started its computation, so a test waiter count cannot race thread startup.
    started: bool,
    /// `None` while the computation runs. Set once, when the computation finishes (ok, error or canceled).
    result: Option<Result<String, FileHashError>>,
}

/// C# `FileHashService` (`public sealed class FileHashService : IFileHasher`).
pub struct FileHashService {
    fs: Arc<dyn FileSystem>,
    reader: Arc<dyn SourceReader>,
    source_bytes: Option<Arc<SourceBytesCache>>,
    texts: Arc<dyn FileHashTexts>,
    /// Computes the content digests (see [`FileHashService::with_sha256`]).
    sha256: Arc<dyn Sha256Provider>,
    /// Keyed by `ignore_case_key(full path)` (C# `StringComparer.OrdinalIgnoreCase`); weight = UTF-16 length * 2 + 64 (C# `Length`).
    cache: Arc<BoundedLruCache<String, HashEntry>>,
    /// Keyed by `ignore_case_key(full path)`. An entry is removed by identity (`Arc::ptr_eq`) when its computation finishes.
    in_flight: Arc<Mutex<HashMap<String, Arc<InFlight>>>>,
    /// C# `_generation`: [`FileHashService::clear`] increments it; a computation that started before a clear is not cached.
    generation: Arc<Mutex<u64>>,
    /// Starts a flight's worker thread. Production: `thread::Builder::spawn`; tests inject a failing one.
    spawner: Spawner,
}

/// Starts the worker closure on a new thread; `Err` when the OS refuses a thread.
pub type Spawner = Arc<dyn Fn(Box<dyn FnOnce() + Send>) -> io::Result<()> + Send + Sync>;

fn spawn_os_thread(job: Box<dyn FnOnce() + Send>) -> io::Result<()> {
    thread::Builder::new().spawn(job).map(drop)
}

impl fmt::Debug for FileHashService {
    /// Required by the workspace lint `missing_debug_implementations` (the trait objects have no `Debug`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileHashService").finish_non_exhaustive()
    }
}

impl FileHashService {
    /// C# `new FileHashService(sourceBytesCache)`: the real file system, `PhysicalSourceReader`, the English texts.
    /// `source_bytes` is the optional whole-file cache (C# `SourceBytesCache?`). `Err` is `InvalidCapacity` and cannot happen for
    /// [`HASH_CACHE_CAPACITY_BYTES`]; it is returned, not unwrapped (AGENTS.md: no `expect` on user-data paths).
    pub fn new(source_bytes: Option<Arc<SourceBytesCache>>) -> Result<Self, InvalidCapacity> {
        Self::with_seams(
            source_bytes,
            Arc::new(pr_core::io::physical::PhysicalFileSystem),
            Arc::new(PhysicalSourceReader),
            Arc::new(EnglishFileHashTexts),
        )
    }

    /// The same service with every OS seam supplied: tests pass fakes (`FileSystem`, `SourceReader`) and their own texts.
    pub fn with_seams(
        source_bytes: Option<Arc<SourceBytesCache>>,
        fs: Arc<dyn FileSystem>,
        reader: Arc<dyn SourceReader>,
        texts: Arc<dyn FileHashTexts>,
    ) -> Result<Self, InvalidCapacity> {
        Ok(Self {
            fs,
            reader,
            source_bytes,
            texts,
            sha256: Arc::new(PortableSha256Provider),
            cache: Arc::new(BoundedLruCache::new(HASH_CACHE_CAPACITY_BYTES, |e: &HashEntry| {
                (e.path.encode_utf16().count() as i64)
                    .saturating_mul(2)
                    .saturating_add(64)
            })?),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            generation: Arc::new(Mutex::new(0)),
            spawner: Arc::new(spawn_os_thread),
        })
    }

    /// Replaces the SHA-256 implementation (default: [`PortableSha256Provider`]). A provider error is a failed hash
    /// ([`FileHashError::Io`]).
    #[must_use]
    pub fn with_sha256(mut self, provider: Arc<dyn Sha256Provider>) -> Self {
        self.sha256 = provider;
        self
    }

    /// Test seam: replaces the worker thread start (a failing spawner simulates thread exhaustion).
    #[doc(hidden)]
    #[must_use]
    pub fn with_spawner_for_tests(mut self, spawner: Spawner) -> Self {
        self.spawner = spawner;
        self
    }

    /// C# `Clear()`: bumps the generation and empties the cache. A computation already in flight still returns its hash but does
    /// not publish it (C# `generation == Volatile.Read(ref _generation)` check in `CompleteIfUnchanged`).
    pub fn clear(&self) {
        *self
            .generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) += 1;
        self.cache.clear();
    }

    /// Test seam (C# `HashCacheCount` reflection): the number of cached paths.
    pub fn cache_count_for_tests(&self) -> usize {
        self.cache.count()
    }

    /// Test seam: how many callers are waiting on the in-flight computation for `path` (`None` when there is none). Lets a test
    /// know a second caller has joined before it releases the computation.
    pub fn in_flight_waiters_for_tests(&self, path: &Path) -> Option<usize> {
        let key = ignore_case_key(&path.to_string_lossy());
        self.in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .and_then(|v| {
                let state = v.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                state.started.then_some(state.waiters)
            })
    }

    /// Test seam (behaviour-neutral): runs the live compute (`compute_and_cache_parts`, the function `get` runs on its worker)
    /// with the service's own seams and caller-chosen fingerprint and generation, so the length/mtime/generation decisions are
    /// observable.
    ///
    /// C# `ComputeAndCacheAsync(path, length, lastWriteUtc, generation, token)`: whole-file path (C# `CanCache(length)` and not a
    /// RAW file, see [`pr_core::catalog::types::is_raw_path`]) reads through `SourceBytesCache` and hashes the bytes in one
    /// call; otherwise the file is streamed through `SourceReader` in [`HASH_STREAM_BUFFER_BYTES`] chunks, checking `cancel`
    /// before each chunk. Then C# `CompleteIfUnchanged`: re-stat, reject a changed fingerprint, publish unless `clear` ran.
    #[doc(hidden)]
    pub fn compute_and_cache_for_tests(
        &self,
        path: &str,
        length: u64,
        last_write_utc: DateTimeUtc,
        generation: u64,
        cancel: &CancelToken,
    ) -> Result<String, FileHashError> {
        compute_and_cache_parts(
            ComputeContext {
                fs: self.fs.as_ref(),
                reader: self.reader.as_ref(),
                source_bytes: self.source_bytes.as_deref(),
                texts: self.texts.clone(),
                sha256: self.sha256.as_ref(),
                cache: self.cache.as_ref(),
                generation_counter: self.generation.as_ref(),
            },
            path,
            length,
            last_write_utc,
            generation,
            cancel,
        )
    }

    /// Streams `reader` through the incremental SHA-256 in [`HASH_STREAM_BUFFER_BYTES`] chunks and returns the upper-case hex digest.
    /// `cancel` is checked before every chunk (C# `SHA256.HashDataAsync(stream, token)`).
    fn hash_stream(
        provider: &dyn Sha256Provider,
        reader: &mut dyn io::Read,
        cancel: &CancelToken,
    ) -> Result<String, FileHashError> {
        let mut hasher = provider.start().map_err(hash_io)?;
        let mut buf = vec![0; HASH_STREAM_BUFFER_BYTES];
        loop {
            if cancel.is_canceled() {
                return Err(FileHashError::Canceled);
            }
            let n = reader.read(&mut buf).map_err(|e| FileHashError::Io(Arc::new(e)))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]).map_err(hash_io)?;
        }
        if cancel.is_canceled() {
            return Err(FileHashError::Canceled);
        }
        Ok(hex_upper(&hasher.finish().map_err(hash_io)?))
    }
}

fn sha256_hex(provider: &dyn Sha256Provider, data: &[u8]) -> Result<String, FileHashError> {
    let mut hasher = provider.start().map_err(hash_io)?;
    hasher.update(data).map_err(hash_io)?;
    Ok(hex_upper(&hasher.finish().map_err(hash_io)?))
}

fn hash_io(error: io::Error) -> FileHashError {
    FileHashError::Io(Arc::new(error))
}

fn hex_upper(digest: &[u8; 32]) -> String {
    digest.iter().map(|b| format!("{b:02X}")).collect()
}

impl FileHasher for FileHashService {
    /// C# `GetAsync(path, cancellationToken)`, as a blocking call. Order of work:
    /// 1. `get_full_path(path)` (C# `Path.GetFullPath`); a rejected path is [`FileHashError::Path`].
    /// 2. `try_get_file_stat` on the full path; `Ok(None)` or an error is [`FileHashError::Io`] (C# `new FileInfo(...).Length` throws).
    /// 3. A cache hit whose length and last write time equal the current stat is returned without reading (C# `TryGet` + `Length` check).
    /// 4. Otherwise `cancel.check()` and join or start the shared computation for the key (see the joining rules below).
    ///
    /// Joining rules (C# `GetAsync` loop): a waiter that is cancelled leaves; when it was the last waiter the computation's token is
    /// cancelled. A waiter that finds a computation already cancelled by its previous waiters removes that entry and starts a fresh
    /// one (the entry is never returned as a result). A cancelled caller always gets [`FileHashError::Canceled`]; it never sees
    /// another caller's cancellation.
    fn get(&self, path: &Path, cancel: &CancelToken) -> Result<String, FileHashError> {
        if cancel.is_canceled() {
            return Err(FileHashError::Canceled);
        }
        let full = pr_core::text::dotnet_path::get_full_path(&path.to_string_lossy()).map_err(FileHashError::Path)?;
        let stat = self
            .fs
            .try_get_file_stat(Path::new(&full))
            .map_err(|e| FileHashError::Io(Arc::new(e)))?
            .ok_or_else(|| FileHashError::Io(Arc::new(io::Error::new(io::ErrorKind::NotFound, "file not found"))))?;
        let key = ignore_case_key(&full);
        if let Some(entry) = self.cache.try_get(&key) {
            if entry.length == stat.length && entry.last_write_utc == stat.last_write_utc {
                return Ok(entry.hash);
            }
            // A fingerprint mismatch invalidates the old entry before a replacement is computed.
            self.cache.remove(&key);
        }
        cancel.check().map_err(|_| FileHashError::Canceled)?;
        loop {
            let (flight, owner) = {
                let mut map = self.in_flight.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(existing) = map.get(&key) {
                    let existing = existing.clone();
                    let mut state = existing.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    // A finished flight is never joined: its result belongs to the file as it was then (the cache already
                    // holds it when it is still valid). `complete_flight` never leaves one registered; this is the guard.
                    if state.result.is_some() {
                        drop(state);
                        if map.get(&key).is_some_and(|f| Arc::ptr_eq(f, &existing)) {
                            map.remove(&key);
                        }
                        continue;
                    }
                    state.waiters += 1;
                    drop(state);
                    (existing, false)
                } else {
                    let flight = Arc::new(InFlight {
                        state: Mutex::new(InFlightState {
                            waiters: 1,
                            started: false,
                            result: None,
                        }),
                        done: Condvar::new(),
                        cancel: CancelToken::new(),
                    });
                    map.insert(key.clone(), flight.clone());
                    (flight, true)
                }
            };
            if owner {
                let generation = *self
                    .generation
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let fs = self.fs.clone();
                let reader = self.reader.clone();
                let source_bytes = self.source_bytes.clone();
                let texts = self.texts.clone();
                let sha256 = self.sha256.clone();
                let cache = self.cache.clone();
                let generation_counter = self.generation.clone();
                let worker_key = key.clone();
                let worker_map = self.in_flight.clone();
                let worker_path = full.clone();
                let worker_flight = flight.clone();
                let spawn_flight = flight.clone();
                let spawn_key = key.clone();
                let spawn_map = self.in_flight.clone();
                let spawned = (self.spawner)(Box::new(move || {
                    {
                        let mut state = worker_flight
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.started = true;
                        worker_flight.done.notify_all();
                    }
                    // A panic in the reader or the hasher must still complete the flight: otherwise every waiter (the
                    // duplicate check passes a token that never fires) would wait for a result that never comes, and the
                    // dead flight would stay in `in_flight`. The panic is a failed hash, never a hang.
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        compute_and_cache_parts(
                            ComputeContext {
                                fs: fs.as_ref(),
                                reader: reader.as_ref(),
                                source_bytes: source_bytes.as_deref(),
                                texts: texts.clone(),
                                sha256: sha256.as_ref(),
                                cache: cache.as_ref(),
                                generation_counter: generation_counter.as_ref(),
                            },
                            &worker_path,
                            stat.length,
                            stat.last_write_utc,
                            generation,
                            &worker_flight.cancel,
                        )
                    }))
                    .unwrap_or_else(|payload| {
                        let text = payload
                            .downcast_ref::<&str>()
                            .map(|t| (*t).to_string())
                            .or_else(|| payload.downcast_ref::<String>().cloned())
                            .unwrap_or_else(|| "unexpected error".to_string());
                        Err(FileHashError::Io(Arc::new(io::Error::other(format!(
                            "hash computation panicked: {text}"
                        )))))
                    });
                    complete_flight(&worker_map, &worker_key, &worker_flight, result);
                }));
                if let Err(error) = spawned {
                    // No worker will ever run: complete the flight as failed and unregister it, so this caller and any
                    // joined waiter get the error and the next call starts a fresh flight instead of joining a dead one.
                    let error = Err(FileHashError::Io(Arc::new(error)));
                    complete_flight(&spawn_map, &spawn_key, &spawn_flight, error);
                }
            }
            let mut state = flight.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            while state.result.is_none() && !cancel.is_canceled() {
                // `CancelToken` has no callback, so a cancel does not wake this waiter by itself: wake periodically and look.
                state = flight
                    .done
                    .wait_timeout(state, CANCEL_POLL_INTERVAL)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
            state.waiters = state.waiters.saturating_sub(1);
            if cancel.is_canceled() {
                if state.waiters == 0 {
                    flight.cancel.cancel();
                }
                return Err(FileHashError::Canceled);
            }
            let result = state.result.clone().unwrap_or(Err(FileHashError::Canceled));
            drop(state);
            if matches!(result, Err(FileHashError::Canceled)) {
                self.cache.remove(&key);
                continue;
            }
            return result;
        }
    }
}

/// Unregisters `flight`, publishes its result and wakes every waiter, all under the map lock: a caller that received the
/// result never finds the flight still registered (C# registers its `TryRemove` continuation before any caller awaits the
/// task). Lock order map then state, as in `get`. A flight whose last waiter left publishes [`FileHashError::Canceled`].
fn complete_flight(
    in_flight: &Mutex<HashMap<String, Arc<InFlight>>>,
    key: &str,
    flight: &Arc<InFlight>,
    result: Result<String, FileHashError>,
) {
    let mut map = in_flight.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut state = flight.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // Also for a cancelled flight (C# `TryRemove` runs on every completion): its entry would otherwise stay until the
    // same path is hashed again. `ptr_eq` never removes a newer flight for the same path.
    if map.get(key).is_some_and(|f| Arc::ptr_eq(f, flight)) {
        map.remove(key);
    }
    state.result = Some(if flight.cancel.is_canceled() {
        Err(FileHashError::Canceled)
    } else {
        result
    });
    flight.done.notify_all();
}

struct ComputeContext<'a> {
    fs: &'a dyn FileSystem,
    reader: &'a dyn SourceReader,
    source_bytes: Option<&'a SourceBytesCache>,
    texts: Arc<dyn FileHashTexts>,
    sha256: &'a dyn Sha256Provider,
    cache: &'a BoundedLruCache<String, HashEntry>,
    generation_counter: &'a Mutex<u64>,
}

fn compute_and_cache_parts(
    context: ComputeContext<'_>,
    path: &str,
    length: u64,
    last_write_utc: DateTimeUtc,
    generation: u64,
    cancel: &CancelToken,
) -> Result<String, FileHashError> {
    let ComputeContext {
        fs,
        reader,
        source_bytes,
        texts,
        sha256,
        cache,
        generation_counter,
    } = context;
    if cancel.is_canceled() {
        return Err(FileHashError::Canceled);
    }
    let path_obj = Path::new(path);
    let hash = if let Some(bytes_cache) = source_bytes {
        if length <= i64::MAX as u64 && !is_raw_path(path) && bytes_cache.can_cache(length as i64) {
            sha256_hex(
                sha256,
                &bytes_cache.get_or_read(path_obj).map_err(FileHashError::Source)?,
            )?
        } else {
            let mut stream = reader
                .open_source(path_obj, SourceReadPriority::Viewer, HASH_STREAM_BUFFER_BYTES)
                .map_err(|e| FileHashError::Io(Arc::new(e)))?;
            FileHashService::hash_stream(sha256, &mut *stream, cancel)?
        }
    } else {
        let mut stream = reader
            .open_source(path_obj, SourceReadPriority::Viewer, HASH_STREAM_BUFFER_BYTES)
            .map_err(|e| FileHashError::Io(Arc::new(e)))?;
        FileHashService::hash_stream(sha256, &mut *stream, cancel)?
    };
    let stat = fs
        .try_get_file_stat(path_obj)
        .map_err(|e| FileHashError::Io(Arc::new(e)))?
        .ok_or_else(|| FileHashError::Io(Arc::new(io::Error::new(io::ErrorKind::NotFound, "file not found"))))?;
    if stat.length != length || stat.last_write_utc != last_write_utc {
        let path = path.to_owned();
        return Err(FileHashError::ChangedWhileHashing {
            path: path.clone(),
            user_text: Arc::new(move || texts.file_changed_while_hashing(&path)),
        });
    }
    if cancel.is_canceled() {
        return Err(FileHashError::Canceled);
    }
    if *generation_counter
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        == generation
    {
        cache.set(
            ignore_case_key(path),
            HashEntry {
                path: path.to_owned(),
                length,
                last_write_utc,
                hash: hash.clone(),
            },
        );
    }
    Ok(hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pr_test_support::TempRoot;

    // New test (C# `GetAsync` never returns a completed in-flight computation to a later caller)
    #[test]
    fn get_replaces_a_finished_flight_that_is_still_registered_instead_of_joining_it() {
        let root = TempRoot::new("file-hash-finished-flight");
        let path = root.join("a.jpg");
        std::fs::write(&path, b"abc").unwrap_or_else(|error| panic!("write: {error}"));
        let service = FileHashService::new(None).unwrap_or_else(|error| panic!("service: {error:?}"));
        let full = pr_core::text::dotnet_path::get_full_path(&path.to_string_lossy())
            .unwrap_or_else(|error| panic!("full path: {error}"));
        let finished = Arc::new(InFlight {
            state: Mutex::new(InFlightState {
                waiters: 0,
                started: true,
                result: Some(Ok("0".repeat(64))),
            }),
            done: Condvar::new(),
            cancel: CancelToken::new(),
        });
        service
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(ignore_case_key(&full), finished);

        let hash = service
            .get(&path, &CancelToken::new())
            .map_err(|error| error.to_string());

        assert_eq!(
            hash.as_deref(),
            Ok("BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD")
        );
        assert_eq!(service.in_flight_waiters_for_tests(Path::new(&full)), None);
    }

    /// Blocks the computation in `start` until the test sends (or drops) the gate.
    struct GatedSha256(Mutex<std::sync::mpsc::Receiver<()>>);

    impl Sha256Provider for GatedSha256 {
        fn start(&self) -> io::Result<Box<dyn Sha256Stream>> {
            let _ = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).recv();
            PortableSha256Provider.start()
        }
    }

    /// Yields until `ready`; the deadline only turns a broken build into a failure instead of a hang.
    fn spin_until(what: &str, ready: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !ready() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
            thread::yield_now();
        }
    }

    // New test: a waiter that has the result must not find the flight still registered. Holding the flight's state lock
    // stops the worker at the publish; by then the flight is unregistered or the worker holds the map lock.
    #[test]
    fn a_flight_is_not_visible_as_registered_when_its_result_is_published() {
        let root = TempRoot::new("file-hash-publish-order");
        let path = root.join("a.jpg");
        std::fs::write(&path, b"abc").unwrap_or_else(|error| panic!("write: {error}"));
        let (gate, opened) = std::sync::mpsc::channel();
        let service = FileHashService::new(None)
            .unwrap_or_else(|error| panic!("service: {error:?}"))
            .with_sha256(Arc::new(GatedSha256(Mutex::new(opened))));
        let full = pr_core::text::dotnet_path::get_full_path(&path.to_string_lossy())
            .unwrap_or_else(|error| panic!("full path: {error}"));
        let key = ignore_case_key(&full);

        thread::scope(|scope| {
            let caller = scope.spawn(|| service.get(&path, &CancelToken::new()));
            spin_until("the computation to start", || {
                service.in_flight_waiters_for_tests(Path::new(&full)) == Some(1)
            });
            let flight = service
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&key)
                .cloned()
                .unwrap_or_else(|| panic!("no flight"));
            let state = flight.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            drop(gate);
            spin_until(
                "the flight to be hidden before its result is published",
                || match service.in_flight.try_lock() {
                    Ok(map) => !map.contains_key(&key),
                    Err(std::sync::TryLockError::WouldBlock) => true,
                    Err(std::sync::TryLockError::Poisoned(map)) => !map.into_inner().contains_key(&key),
                },
            );
            drop(state);
            assert!(caller.join().is_ok_and(|result| result.is_ok()));
        });
        assert_eq!(service.in_flight_waiters_for_tests(Path::new(&full)), None);
    }
}
