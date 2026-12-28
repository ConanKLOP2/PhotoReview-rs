//! Port of `PhotoReview.App.Shared/Coordinators/FolderLoadCoordinator.cs` (`LoadAsync` up to the Explorer `orderSettled` return): the
//! synchronous prefix, the scan job, and the continuation that applies the scan to the catalog. The rest is `reload.rs` and `skipped.rs`.
//! The load of a list of photos ([`CatalogSource::List`]) is Rust-only.

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_core::abstractions::{FileStat, FileSystem, SkippedEntry, SkippedKind};
use pr_core::catalog::explorer_types::{ExplorerGroupState, ExplorerOrderStatus, ExplorerViewSnapshot};
use pr_core::catalog::snapshot_validator::try_validate;
use pr_core::catalog::sorting::sort_entries;
use pr_core::catalog::types::{
    CatalogEntry, ExplorerQueryHandle, JPEG_EXTENSIONS, RAW_EXTENSIONS, extension_in, get_extension, is_listed_media,
};
use pr_core::file_actions::errors::path_to_journal_string;
use pr_core::model::{ImageSortMode, RawPairMode, uses_explorer_order};
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::{
    get_directory_name, get_file_name, get_file_name_without_extension, get_full_path, root_length,
    trim_ending_directory_separator,
};
use pr_core::text::{cmp_ignore_case, eq_ignore_case, ignore_case_key};
use pr_core::time::DateTimeUtc;

use super::state::{
    ActiveLoad, CatalogSource, EXPLORER_BATCH_SIZE, EXPLORER_QUERY_TIMEOUT, ExplorerSlot, FolderLoadCoordinator,
    FolderLoadCx, FolderLoadError, FolderLoadEvent, FolderLoadStep, FolderLoadUpdate, FolderPerf, LOGGED_SKIPPED_LIMIT,
    ListReport, ListScanOutput, LoadPhase, ProbeState, ScanFailure, ScanOutput, WorkerLane,
};

/// Everything the scan job needs, captured on the UI thread at load start.
/// The job never sees the catalog, the sink or the live settings.
pub(super) struct ScanJobInput {
    pub file_system: Arc<dyn FileSystem>,
    /// Normalized folder.
    pub folder: String,
    pub token: CancelToken,
    pub raw_enabled: bool,
    pub webp_heic_enabled: bool,
    /// Rust-only: videos are entries too.
    pub video_enabled: bool,
    /// `Separate` when `raw_enabled` is false (C# `rawEnabled ? RawPairMode : Separate`).
    pub raw_pair_mode: RawPairMode,
    pub sort_mode: ImageSortMode,
    pub perf: Option<Arc<dyn FolderPerf>>,
    pub load_generation: i64,
}

fn mark(perf: &Option<Arc<dyn FolderPerf>>, generation: i64, phase: &str, value: Option<i64>) {
    if let Some(perf) = perf {
        perf.mark(generation, phase, value, "");
    }
}

fn is_xmp(path: &str) -> bool {
    eq_ignore_case(get_extension(path), ".xmp")
}

/// The text of a caught panic payload.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "unexpected error".to_string()
    }
}

fn count_i32(count: usize) -> i32 {
    i32::try_from(count).unwrap_or(i32::MAX)
}

/// The scan job body (runs on `WorkerLane::Scan`; C# `Task.Run(() => { .. })`).
/// Listing predicate = listed media (`is_listed_media(path, raw, webp_heic, video)`) OR (RAW on and extension `.xmp`,
/// OrdinalIgnoreCase). Once the token is canceled the predicate rejects every entry (the Rust `FileSystem` listing cannot be
/// aborted from the predicate) and the job returns `Canceled` after the listing. Sidecars are split from
/// images; entries keep `length`/`last_write_utc` from the listing stat; sort with `sort_entries(&scanned, sort_mode, None)`;
/// the result takes the FIRST scanned entry per case-insensitive path (`ignore_case_key`). Marks "scanned"(count) and "sorted".
pub(super) fn run_scan(input: ScanJobInput) -> Result<ScanOutput, ScanFailure> {
    let ScanJobInput {
        file_system,
        folder,
        token,
        raw_enabled,
        webp_heic_enabled,
        video_enabled,
        raw_pair_mode,
        sort_mode,
        perf,
        load_generation,
    } = input;

    if !file_system.directory_exists(Path::new(&folder)) {
        return Err(ScanFailure::Failed(FolderLoadError::DirectoryNotFound { folder }));
    }
    let mut skipped = Vec::new();
    let listed = {
        let include = |path: &Path| {
            // the predicate runs once per directory entry; after a cancel it accepts nothing.
            if token.is_canceled() {
                return false;
            }
            let text = path.to_string_lossy();
            is_listed_media(&text, raw_enabled, webp_heic_enabled, video_enabled) || (raw_enabled && is_xmp(&text))
        };
        file_system.enumerate_files_with_stat(Path::new(&folder), &include, &mut |entry| skipped.push(entry))
    };
    if token.is_canceled() {
        return Err(ScanFailure::Canceled);
    }
    let all_scanned = listed.map_err(|error| ScanFailure::Failed(FolderLoadError::Io(error)))?;

    let mut sidecar_paths = Vec::new();
    let mut scanned = Vec::new();
    for (path, stat) in all_scanned {
        // a name with an unpaired UTF-16 surrogate cannot be a `String`; `to_string_lossy` would give it
        // the name of ANOTHER file (a sibling really named with U+FFFD) and every later Move/Copy/Recycle/Undo would
        // act on that one. C# refuses such a path (`UnrepresentablePath`) before it mutates anything. The entry is not
        // loaded and is reported as skipped, so it is never reachable by an operation.
        // A representable path is moved into its `String`, not copied.
        let text = match path.into_os_string().into_string() {
            Ok(text) => text,
            Err(raw) => {
                let path = PathBuf::from(raw);
                let relevant = {
                    let lossy = path.to_string_lossy();
                    is_xmp(&lossy) || is_listed_media(&lossy, raw_enabled, webp_heic_enabled, video_enabled)
                };
                if relevant && let Err(error) = path_to_journal_string(&path) {
                    skipped.push(SkippedEntry {
                        path,
                        reason: error.message,
                        kind: SkippedKind::FileUnreadable,
                    });
                }
                continue;
            }
        };
        if is_xmp(&text) {
            // `.xmp` is never a supported image.
            sidecar_paths.push(text);
            continue;
        }
        if !is_listed_media(&text, raw_enabled, webp_heic_enabled, video_enabled) {
            continue;
        }
        let Ok(mut entry) = CatalogEntry::new(text) else {
            continue;
        };
        if let Some(stat) = stat {
            entry.length = Some(i64::try_from(stat.length).unwrap_or(i64::MAX));
            entry.last_write_utc = Some(stat.last_write_utc);
        }
        scanned.push(entry);
    }
    mark(&perf, load_generation, "scanned", i64::try_from(scanned.len()).ok());
    if token.is_canceled() {
        return Err(ScanFailure::Canceled);
    }

    // Sort the scanned entries directly so stat metadata travels with each item; every sorted entry is replaced by the
    // FIRST scanned entry with the same case-insensitive path (C# `firstByPath` with `TryAdd`).
    let sorted = sort_entries(&scanned, sort_mode, None);
    let mut first_by_path: HashMap<String, usize> = HashMap::with_capacity(scanned.len());
    for (index, entry) in scanned.iter().enumerate() {
        first_by_path.entry(ignore_case_key(entry.path())).or_insert(index);
    }
    // Without case-insensitive duplicates every key maps back to the sorted entry itself: no second lookup.
    let entries: Vec<CatalogEntry> = if first_by_path.len() == scanned.len() {
        sorted
    } else {
        sorted
            .iter()
            .map(|entry| {
                first_by_path
                    .get(&ignore_case_key(entry.path()))
                    .and_then(|index| scanned.get(*index))
                    .unwrap_or(entry)
                    .clone()
            })
            .collect()
    };
    mark(&perf, load_generation, "sorted", None);

    let scanned_files = scanned.iter().map(|entry| entry.path().to_owned()).collect();
    Ok(ScanOutput {
        scanned_files,
        entries,
        sidecar_paths,
        skipped,
        raw_pair_mode,
    })
}

/// Everything the scan job of a list needs, captured on the UI thread at load start.
struct ListScanInput {
    file_system: Arc<dyn FileSystem>,
    paths: Arc<[String]>,
    token: CancelToken,
    raw_enabled: bool,
    webp_heic_enabled: bool,
    video_enabled: bool,
    raw_pair_mode: RawPairMode,
    sort_mode: ImageSortMode,
    perf: Option<Arc<dyn FolderPerf>>,
    load_generation: i64,
}

/// The listed photos of one folder.
struct ListFolder {
    folder: String,
    /// `ignore_case_key` of the listed file names.
    wanted: HashSet<String>,
}

/// The JPEG and RAW files of one name in one folder: how many there are, and how many of them are listed.
#[derive(Default)]
struct Stem {
    jpeg: u32,
    raw: u32,
    wanted_jpeg: u32,
    wanted_raw: u32,
}

impl Stem {
    /// Exactly one JPEG and one RAW: what the folder view pairs.
    fn is_pair(&self) -> bool {
        self.jpeg == 1 && self.raw == 1
    }

    /// A listed half of a pair brings the other one. An ambiguous name never adds a file that was not listed.
    fn take_all(&self) -> bool {
        self.is_pair() && self.wanted_jpeg + self.wanted_raw > 0
    }

    /// One listed JPEG and one listed RAW of an ambiguous name: they pair in the list view only.
    fn pairs_only_in_list(&self) -> bool {
        !self.is_pair() && self.wanted_jpeg == 1 && self.wanted_raw == 1
    }
}

/// The file names (`ignore_case_key`) that the capture rule adds to the listed ones, and the stems that pair in the
/// list view only. The folder view gives `<stem>.xmp` of such a stem to no file, so the list must not either.
fn capture_partners(
    images: &[(String, Option<FileStat>)],
    wanted: &HashSet<String>,
) -> (HashSet<String>, HashSet<String>) {
    let mut stems: HashMap<String, Stem> = HashMap::new();
    let mut members: Vec<(String, String)> = Vec::new();
    for (path, _) in images {
        let extension = get_extension(path);
        let is_jpeg = extension_in(JPEG_EXTENSIONS, extension);
        if !is_jpeg && !extension_in(RAW_EXTENSIONS, extension) {
            continue;
        }
        let stem_key = ignore_case_key(get_file_name_without_extension(path));
        let name_key = ignore_case_key(get_file_name(path));
        let listed = u32::from(wanted.contains(&name_key));
        let stem = stems.entry(stem_key.clone()).or_default();
        if is_jpeg {
            stem.jpeg += 1;
            stem.wanted_jpeg += listed;
        } else {
            stem.raw += 1;
            stem.wanted_raw += listed;
        }
        members.push((stem_key, name_key));
    }
    let partners = members
        .into_iter()
        .filter(|(stem, _)| stems.get(stem).is_some_and(Stem::take_all))
        .map(|(_, name)| name)
        .collect();
    let list_only = stems
        .into_iter()
        .filter(|(_, stem)| stem.pairs_only_in_list())
        .map(|(key, _)| key)
        .collect();
    (partners, list_only)
}

/// The scan job of a list (runs on `WorkerLane::Scan`). Each folder of the list is listed once, without opening a file,
/// and the listed photos are taken from that listing, with the other half of a capture when the pair mode groups them.
/// A folder that cannot be listed is counted. When its drive or share root is unreachable too, the other folders of that
/// root are not tried, so a dead share costs its OS timeout once and not once per folder.
/// Order: the app's sort (`Default` = by name; never Explorer's), ties by full path.
fn run_list_scan(input: ListScanInput) -> Result<ListScanOutput, ScanFailure> {
    let ListScanInput {
        file_system,
        paths,
        token,
        raw_enabled,
        webp_heic_enabled,
        video_enabled,
        raw_pair_mode,
        sort_mode,
        perf,
        load_generation,
    } = input;
    let is_image = |path: &str| is_listed_media(path, raw_enabled, webp_heic_enabled, video_enabled);

    let mut report = ListReport::default();
    let mut folders: Vec<ListFolder> = Vec::new();
    let mut folder_at: HashMap<String, usize> = HashMap::new();
    for path in paths.iter() {
        if token.is_canceled() {
            return Err(ScanFailure::Canceled);
        }
        let Ok(full) = get_full_path(path) else {
            report.missing_files += 1;
            continue;
        };
        let Some(folder) = get_directory_name(&full) else {
            report.missing_files += 1;
            continue;
        };
        if !is_image(&full) {
            report.unsupported_files += 1;
            continue;
        }
        let at = *folder_at.entry(ignore_case_key(&folder)).or_insert_with(|| {
            folders.push(ListFolder {
                folder,
                wanted: HashSet::new(),
            });
            folders.len() - 1
        });
        if let Some(listed) = folders.get_mut(at) {
            listed.wanted.insert(ignore_case_key(get_file_name(&full)));
        }
    }

    let mut entries: Vec<CatalogEntry> = Vec::with_capacity(paths.len());
    let mut sidecar_paths = Vec::new();
    let mut skipped = Vec::new();
    let mut dead_roots: HashSet<String> = HashSet::new();
    for ListFolder { folder, wanted } in folders {
        if token.is_canceled() {
            return Err(ScanFailure::Canceled);
        }
        let root = folder.get(..root_length(&folder)).unwrap_or_default();
        let root_key = ignore_case_key(root);
        let directory = Path::new(&folder);
        let listed = if dead_roots.contains(&root_key) {
            None
        } else if file_system.directory_exists(directory) {
            let mut interrupted = false;
            let include = |path: &Path| {
                if token.is_canceled() {
                    return false;
                }
                let text = path.to_string_lossy();
                is_image(&text) || (raw_enabled && is_xmp(&text))
            };
            file_system
                .enumerate_files_with_stat(directory, &include, &mut |entry| {
                    interrupted |= entry.kind == SkippedKind::ListingInterrupted;
                    skipped.push(entry);
                })
                .ok()
                .map(|files| (files, interrupted))
        } else {
            if !root.is_empty() && (root.len() == folder.len() || !file_system.directory_exists(Path::new(root))) {
                dead_roots.insert(root_key);
            }
            None
        };
        if token.is_canceled() {
            return Err(ScanFailure::Canceled);
        }
        let Some((files, interrupted)) = listed else {
            report.unreachable_folders += 1;
            report.unreachable_files += wanted.len();
            continue;
        };

        let mut images = Vec::with_capacity(files.len());
        let mut sidecars = Vec::new();
        for (path, stat) in files {
            // A name with an unpaired surrogate is never a listed photo (see `run_scan`).
            let Ok(text) = path.into_os_string().into_string() else {
                continue;
            };
            if is_xmp(&text) {
                sidecars.push(text);
            } else if is_image(&text) {
                images.push((text, stat));
            }
        }
        let (partners, list_only) = if raw_pair_mode == RawPairMode::Separate {
            (HashSet::new(), HashSet::new())
        } else {
            capture_partners(&images, &wanted)
        };
        sidecar_paths.extend(
            sidecars
                .into_iter()
                .filter(|path| !list_only.contains(&ignore_case_key(get_file_name_without_extension(path)))),
        );
        let mut taken: HashSet<String> = HashSet::new();
        for (text, stat) in images {
            let key = ignore_case_key(get_file_name(&text));
            if !(wanted.contains(&key) || partners.contains(&key)) || !taken.insert(key) {
                continue;
            }
            let Ok(mut entry) = CatalogEntry::new(text) else {
                continue;
            };
            if let Some(stat) = stat {
                entry.length = Some(i64::try_from(stat.length).unwrap_or(i64::MAX));
                entry.last_write_utc = Some(stat.last_write_utc);
            }
            entries.push(entry);
        }
        let absent = wanted.iter().filter(|key| !taken.contains(*key)).count();
        if interrupted {
            report.unreachable_files += absent;
        } else {
            report.missing_files += absent;
        }
    }
    mark(&perf, load_generation, "scanned", i64::try_from(entries.len()).ok());

    // `sort_entries` is stable: what it leaves tied (equal names in different folders) stays in full-path order.
    entries.sort_by(|a, b| cmp_ignore_case(a.path(), b.path()).then_with(|| a.path().cmp(b.path())));
    let sort_mode = if sort_mode == ImageSortMode::Default {
        ImageSortMode::Name
    } else {
        sort_mode
    };
    let entries = sort_entries(&entries, sort_mode, None);
    mark(&perf, load_generation, "sorted", None);
    if token.is_canceled() {
        return Err(ScanFailure::Canceled);
    }

    Ok(ListScanOutput {
        entries,
        sidecar_paths,
        skipped,
        report,
        raw_pair_mode,
    })
}

/// What `begin_load` hands to the load it started.
struct LoadStart {
    load_id: u64,
    token: CancelToken,
    load_generation: i64,
    order_gate_released: bool,
}

impl FolderLoadCoordinator {
    /// Supersedes the previous load: cancels its token, takes a new token, `load_id` and folder generation, and releases
    /// its pending-order gate.
    fn begin_load(&mut self) -> LoadStart {
        if let Some(previous) = self.active.take() {
            previous.token.cancel();
        }
        let token = CancelToken::new();
        let load_generation = self.deps.clock.next_folder();
        // A superseded load's gate must not strand navigation that is waiting on it.
        let order_gate_released = std::mem::take(&mut self.order_gate_open);
        self.next_load_id += 1;
        LoadStart {
            load_id: self.next_load_id,
            token,
            load_generation,
            order_gate_released,
        }
    }

    pub(super) fn perf_mark(&self, generation: i64, phase: &str, value: Option<i64>) {
        mark(&self.deps.perf, generation, phase, value);
    }

    pub(super) fn perf_mark_value(&self, generation: i64, phase: &str, value: usize) {
        mark(&self.deps.perf, generation, phase, i64::try_from(value).ok());
    }

    /// C# `LoadAsync(folder, initialPath)`, synchronous prefix (UI thread). Order of effects:
    /// 1. `Disposed` / `BlankFolder` errors (no side effect).
    /// 2. cancel the previous load's token; new token and `load_id`; `clock.next_folder()`; release the previous pending-order
    ///    gate (`finish_load` of the superseded load is NOT run, its events are dropped by `load_id`).
    /// 3. `perf "start"`; normalize the folder (`get_full_path` then `trim_ending_directory_separator`).
    ///    A failure here calls `cx.sink.on_failed(folder, ..)` (folder as given for an invalid path) and the load is finished.
    ///    A missing folder is NOT probed here (Rust-only): the scan job probes it on its worker and reports
    ///    `DirectoryNotFound` through `ScanFinished` -> `on_failed(normalized folder, ..)`.
    /// 4. snapshot of the settings (sort mode, RAW, RAW pair mode, WebP/HEIC), once.
    /// 5. Explorer: only when `uses_explorer_order(sort_mode)`: create the `ExplorerQueryHandle`, publish it to
    ///    `latest_explorer`, submit the query on `WorkerLane::Explorer` BEFORE the scan. Otherwise placeholder snapshot,
    ///    `latest_explorer.set(None)`, perf "explorerSkipped".
    /// 6. submit the scan + sort job on `WorkerLane::Scan`.
    ///
    /// Returns `Ok(Pending)` while waiting for events, `Ok(Finished)` when the load ended synchronously (an invalid path).
    pub fn load(
        &mut self,
        cx: &mut FolderLoadCx<'_>,
        folder: &str,
        initial_path: Option<&str>,
    ) -> Result<FolderLoadUpdate, FolderLoadError> {
        if self.disposed {
            return Err(FolderLoadError::Disposed);
        }
        if folder.trim().is_empty() {
            return Err(FolderLoadError::BlankFolder);
        }

        let LoadStart {
            load_id,
            token,
            load_generation,
            order_gate_released,
        } = self.begin_load();
        let finished = FolderLoadUpdate {
            step: FolderLoadStep::Finished,
            order_gate_released,
        };
        self.perf_mark(load_generation, "start", None);

        // Trim after get_full_path: trimming first turned the root "C:\" into "C:" (the drive's current directory).
        let full = match get_full_path(folder) {
            Ok(full) => full,
            Err(error) => {
                cx.sink.on_failed(folder, &FolderLoadError::InvalidPath(error));
                return Ok(finished);
            }
        };
        let folder = trim_ending_directory_separator(&full).to_owned();
        // Rust-only (C# probes `DirectoryExists` before its first await): the existence probe is the first step of the
        // scan job, not a call on the UI thread. On a dead share or a sleeping disk it used to freeze the window for the OS timeout.

        // Snapshot once per load: the scan runs on a worker while the catalog is filled on the UI thread later; reading the
        // live settings in both places lets a Settings change in between list RAW files but never pair them.
        let settings = self.deps.settings_store.current();
        let sort_mode = settings.image_sort_mode_or_default();
        let raw_enabled = settings.raw_support_enabled;
        let raw_pair_mode = if raw_enabled {
            settings.raw_pair_mode
        } else {
            RawPairMode::Separate
        };
        let webp_heic_enabled = settings.webp_heic_support_enabled;
        // Rust-only: a folder opened at a video keeps listing videos until another folder is loaded.
        if self
            .videos_folder
            .as_deref()
            .is_some_and(|shown| !eq_ignore_case(shown, &folder))
        {
            self.videos_folder = None;
        }
        let video_enabled = self.videos_listed || self.videos_folder.is_some();

        // perf(startup): the Explorer query needs only the folder, so it is submitted before the scan.
        let explorer = if uses_explorer_order(sort_mode) {
            let handle = ExplorerQueryHandle::new();
            if let Some(latest) = &self.deps.latest_explorer {
                latest.set(Some(handle.clone()));
            }
            self.submit_explorer_query(load_id, load_generation, &folder, &token, handle.clone());
            ExplorerSlot::Pending(handle)
        } else {
            // Default / NameAscending / NameDescending are decided by the app: the query is never started and an already
            // completed "unavailable" result takes the early path (order settled, no gate, ReplaceOrder never called).
            self.perf_mark(load_generation, "explorerSkipped", None);
            if let Some(latest) = &self.deps.latest_explorer {
                latest.set(None); // Diagnostics shows "not queried" rather than the placeholder result
            }
            ExplorerSlot::Unavailable(Arc::new(ExplorerViewSnapshot {
                folder: folder.clone(),
                ordered_paths: Vec::new(),
                sort_columns: Vec::new(),
                group_state: ExplorerGroupState::None,
                status: ExplorerOrderStatus::NativeViewUnavailable,
                reason: Some("Explorer order not used by this sort mode".to_owned()),
                captured_utc: DateTimeUtc::now(),
            }))
        };

        let input = ScanJobInput {
            file_system: Arc::clone(&self.deps.file_system),
            folder: folder.clone(),
            token: token.clone(),
            raw_enabled,
            webp_heic_enabled,
            video_enabled,
            raw_pair_mode,
            sort_mode,
            perf: self.deps.perf.clone(),
            load_generation,
        };
        self.deps.worker.submit(
            WorkerLane::Scan,
            Box::new(move || FolderLoadEvent::ScanFinished {
                load_id,
                // A panic in the listing or the sort must still finish the load: without `ScanFinished` the load would
                // stay in `Scanning` for good (the user could not open a folder again until a new load superseded it).
                outcome: catch_unwind(AssertUnwindSafe(|| run_scan(input))).unwrap_or_else(|payload| {
                    Err(ScanFailure::Failed(FolderLoadError::Io(std::io::Error::other(
                        panic_text(payload.as_ref()),
                    ))))
                }),
            }),
        );

        self.active = Some(ActiveLoad {
            load_id,
            folder,
            initial_path: initial_path.map(str::to_owned),
            token,
            load_generation,
            phase: LoadPhase::Scanning,
            explorer,
            skipped: Vec::new(),
            scanned_files: Arc::from(Vec::new()),
            interaction_generation: 0,
            presentation_generation: 0,
            owns_order_gate: false,
            probe: ProbeState::None,
            videos_listed: video_enabled,
        });
        Ok(FolderLoadUpdate {
            step: FolderLoadStep::Pending,
            order_gate_released,
        })
    }

    /// Loads `source`. A folder is [`load`](Self::load). A list supersedes the running load in the same way and then
    /// scans its folders on `WorkerLane::Scan`: nothing touches the disk on the calling thread. It reads and writes no
    /// session, asks Explorer nothing and probes no file. The sink gets `reset_caches`, `on_list_ready` (without the
    /// reset, and with the catalog kept, when nothing can be shown), then
    /// `on_files_skipped` (when a listing skipped something) and `present` (when a photo was found); `initial_path` is
    /// shown first when it is in the catalog. A failure reaches `on_failed` with the title as the folder.
    ///
    /// Errors: `Disposed`; `BlankFolder` for a blank folder (a list may be empty).
    pub fn load_source(
        &mut self,
        cx: &mut FolderLoadCx<'_>,
        source: &CatalogSource,
        initial_path: Option<&str>,
    ) -> Result<FolderLoadUpdate, FolderLoadError> {
        match source {
            CatalogSource::Folder(folder) => self.load(cx, folder, initial_path),
            CatalogSource::List { title, paths } => self.load_list(title, Arc::clone(paths), initial_path),
        }
    }

    fn load_list(
        &mut self,
        title: &str,
        paths: Arc<[String]>,
        initial_path: Option<&str>,
    ) -> Result<FolderLoadUpdate, FolderLoadError> {
        if self.disposed {
            return Err(FolderLoadError::Disposed);
        }
        let LoadStart {
            load_id,
            token,
            load_generation,
            order_gate_released,
        } = self.begin_load();
        self.perf_mark(load_generation, "start", None);
        if let Some(latest) = &self.deps.latest_explorer {
            latest.set(None);
        }

        let settings = self.deps.settings_store.current();
        let raw_enabled = settings.raw_support_enabled;
        let input = ListScanInput {
            file_system: Arc::clone(&self.deps.file_system),
            paths,
            token: token.clone(),
            raw_enabled,
            webp_heic_enabled: settings.webp_heic_support_enabled,
            video_enabled: self.videos_listed,
            raw_pair_mode: if raw_enabled {
                settings.raw_pair_mode
            } else {
                RawPairMode::Separate
            },
            sort_mode: settings.image_sort_mode_or_default(),
            perf: self.deps.perf.clone(),
            load_generation,
        };
        self.deps.worker.submit(
            WorkerLane::Scan,
            Box::new(move || FolderLoadEvent::ListScanFinished {
                load_id,
                outcome: catch_unwind(AssertUnwindSafe(|| run_list_scan(input))).unwrap_or_else(|payload| {
                    Err(ScanFailure::Failed(FolderLoadError::Io(std::io::Error::other(
                        panic_text(payload.as_ref()),
                    ))))
                }),
            }),
        );

        self.active = Some(ActiveLoad {
            load_id,
            folder: title.to_owned(),
            initial_path: initial_path.map(str::to_owned),
            token,
            load_generation,
            phase: LoadPhase::Scanning,
            // A list never queries Explorer; the slot is not read.
            explorer: ExplorerSlot::Failed,
            skipped: Vec::new(),
            scanned_files: Arc::from(Vec::new()),
            interaction_generation: 0,
            presentation_generation: 0,
            owns_order_gate: false,
            probe: ProbeState::None,
            videos_listed: self.videos_listed,
        });
        Ok(FolderLoadUpdate {
            step: FolderLoadStep::Pending,
            order_gate_released,
        })
    }

    /// The continuation of a list scan.
    fn on_list_scan_finished(
        &mut self,
        cx: &mut FolderLoadCx<'_>,
        load_id: u64,
        outcome: Result<ListScanOutput, ScanFailure>,
    ) -> FolderLoadUpdate {
        let Some(active) = self
            .active
            .as_ref()
            .filter(|a| a.load_id == load_id && a.phase == LoadPhase::Scanning)
        else {
            return FolderLoadUpdate {
                step: FolderLoadStep::Ignored,
                order_gate_released: false,
            };
        };
        let token = active.token.clone();
        let load_generation = active.load_generation;
        let title = active.folder.clone();
        let initial_path = active.initial_path.clone();
        let videos_listed = active.videos_listed;

        let scan = match outcome {
            Ok(scan) => scan,
            Err(ScanFailure::Canceled) => return self.finish_load(cx, load_id),
            Err(ScanFailure::Failed(error)) => {
                self.report_load_error(cx, load_id, &error);
                return self.finish_load(cx, load_id);
            }
        };
        let requested_path = match initial_path.as_deref().map(get_full_path).transpose() {
            Ok(path) => path,
            Err(error) => {
                self.report_load_error(cx, load_id, &FolderLoadError::InvalidPath(error));
                return self.finish_load(cx, load_id);
            }
        };
        if token.is_canceled() || !self.deps.clock.is_folder_current(load_generation) {
            return self.finish_load(cx, load_id);
        }

        let ListScanOutput {
            entries,
            sidecar_paths,
            skipped,
            report,
            raw_pair_mode,
        } = scan;
        if entries.is_empty() {
            // Nothing to show: what was on screen stays.
            cx.sink.on_list_ready(&title, 0, &report);
            if !skipped.is_empty() {
                self.log_skipped(&title, &skipped);
                cx.sink.on_files_skipped(&title, &skipped);
            }
            return self.finish_load(cx, load_id);
        }
        cx.sink.reset_caches();
        cx.catalog.set_videos_listed(videos_listed);
        cx.catalog.reset(entries, raw_pair_mode, Some(&sidecar_paths));
        cx.sink.on_list_ready(&title, count_i32(cx.catalog.count()), &report);
        if !skipped.is_empty() {
            self.log_skipped(&title, &skipped);
            cx.sink.on_files_skipped(&title, &skipped);
        }
        self.perf_mark(load_generation, "catalogReady", None);

        let resume_index = requested_path.as_deref().map_or(-1, |path| cx.catalog.index_of(path));
        let target_index = resume_index.max(0);
        cx.catalog.set_current(target_index);
        cx.sink.present(target_index, self.deps.clock.current_navigation());
        self.finish_load(cx, load_id)
    }

    fn log_skipped(&self, folder: &str, skipped: &[SkippedEntry]) {
        let listed: Vec<String> = skipped
            .iter()
            .take(LOGGED_SKIPPED_LIMIT)
            .map(|entry| format!("{} ({})", entry.path.display(), entry.reason))
            .collect();
        self.deps.log.warn(&format!(
            "Folder scan skipped {} unreadable entr(y/ies) in '{}': {}",
            skipped.len(),
            folder,
            listed.join("; ")
        ));
    }

    /// Submits the Explorer query on its own lane. The job completes the shared handle (also published to
    /// `LatestExplorerSnapshot`) and returns the snapshot; a panic in the provider is a failed query (`None`).
    fn submit_explorer_query(
        &self,
        load_id: u64,
        load_generation: i64,
        folder: &str,
        token: &CancelToken,
        handle: ExplorerQueryHandle,
    ) {
        let provider = Arc::clone(&self.deps.explorer_order);
        let perf = self.deps.perf.clone();
        let folder = folder.to_owned();
        let token = token.clone();
        self.deps.worker.submit(
            WorkerLane::Explorer,
            Box::new(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    provider.try_get_snapshot_progressive(
                        Path::new(&folder),
                        EXPLORER_QUERY_TIMEOUT,
                        None,
                        EXPLORER_BATCH_SIZE,
                        &token,
                    )
                }));
                let snapshot = match outcome {
                    Ok(snapshot) => {
                        if let Some(perf) = &perf {
                            let count = i64::try_from(snapshot.ordered_paths.len()).ok();
                            perf.mark(
                                load_generation,
                                "explorerSnapshot",
                                count,
                                &format!("{:?}", snapshot.status),
                            );
                        }
                        handle.complete(snapshot);
                        handle.snapshot()
                    }
                    Err(_) => {
                        if let Some(perf) = &perf {
                            perf.mark(load_generation, "explorerSnapshot", None, "Panic");
                        }
                        handle.fail();
                        None
                    }
                };
                FolderLoadEvent::ExplorerFinished { load_id, snapshot }
            }),
        );
    }

    /// Delivers a worker result (UI thread only). Dispatches to `on_scan_finished` (this file), `on_explorer_finished`
    /// (`reload.rs`) and `on_probe_finished` (`skipped.rs`). An event whose `load_id` is not the active load's is dropped
    /// with `FolderLoadStep::Ignored` (INV-9). A disposed coordinator ignores everything.
    pub fn handle_event(&mut self, cx: &mut FolderLoadCx<'_>, event: FolderLoadEvent) -> FolderLoadUpdate {
        if self.disposed {
            return FolderLoadUpdate {
                step: FolderLoadStep::Ignored,
                order_gate_released: false,
            };
        }
        match event {
            FolderLoadEvent::ScanFinished { load_id, outcome } => self.on_scan_finished(cx, load_id, outcome),
            FolderLoadEvent::ListScanFinished { load_id, outcome } => self.on_list_scan_finished(cx, load_id, outcome),
            FolderLoadEvent::ExplorerFinished { load_id, snapshot } => self.on_explorer_finished(cx, load_id, snapshot),
            FolderLoadEvent::ProbeFinished { load_id, outcome } => self.on_probe_finished(cx, load_id, outcome),
        }
    }

    /// C# continuation of `await Task.Run(scan)` for one `ScanFinished` event.
    pub(super) fn on_scan_finished(
        &mut self,
        cx: &mut FolderLoadCx<'_>,
        load_id: u64,
        outcome: Result<ScanOutput, ScanFailure>,
    ) -> FolderLoadUpdate {
        // Guard 1 (INV-9): only the active load, and only while it waits for its scan.
        let Some(active) = self
            .active
            .as_ref()
            .filter(|a| a.load_id == load_id && a.phase == LoadPhase::Scanning)
        else {
            return FolderLoadUpdate {
                step: FolderLoadStep::Ignored,
                order_gate_released: false,
            };
        };
        let token = active.token.clone();
        let load_generation = active.load_generation;
        let folder = active.folder.clone();
        let initial_path = active.initial_path.clone();
        let videos_listed = active.videos_listed;

        let scan = match outcome {
            Ok(scan) => scan,
            Err(ScanFailure::Canceled) => return self.finish_load(cx, load_id),
            Err(ScanFailure::Failed(error)) => {
                self.report_load_error(cx, load_id, &error);
                return self.finish_load(cx, load_id);
            }
        };
        self.perf_mark(load_generation, "sortResumed", None);

        // A file opened directly keeps its real place in the sorted order: the resume below looks it up by path.
        let requested_path = match initial_path.as_deref().map(get_full_path).transpose() {
            Ok(path) => path,
            Err(error) => {
                self.report_load_error(cx, load_id, &FolderLoadError::InvalidPath(error));
                return self.finish_load(cx, load_id);
            }
        };

        // Guard 2 (token) and guard 3 (folder generation): the load was superseded or the folder changed under it.
        if token.is_canceled() || !self.deps.clock.is_folder_current(load_generation) {
            return self.finish_load(cx, load_id);
        }

        let ScanOutput {
            scanned_files,
            entries,
            sidecar_paths,
            skipped,
            raw_pair_mode,
        } = scan;

        cx.sink.reset_caches();
        if let Some(writer) = &self.deps.session_writer {
            writer.flush(); // a pending write for this folder must be visible to load
        }
        let session = match self.deps.session_store.load(&folder) {
            Ok(session) => session,
            Err(_) => {
                self.report_load_error(cx, load_id, &FolderLoadError::BlankFolder);
                return self.finish_load(cx, load_id);
            }
        };
        // Rust-only: an Undo puts a video back only into a list that shows videos.
        cx.catalog.set_videos_listed(videos_listed);
        cx.catalog.reset(entries, raw_pair_mode, Some(&sidecar_paths));
        cx.sink
            .on_catalog_ready(&folder, count_i32(cx.catalog.count()), &session);
        if !skipped.is_empty() {
            self.log_skipped(&folder, &skipped);
            cx.sink.on_files_skipped(&folder, &skipped);
        }
        self.perf_mark(load_generation, "catalogReady", None);

        let interaction_generation = self.deps.clock.current_interaction();
        let mut resume_path = requested_path.or_else(|| session.current_path.clone());
        let scanned_files: Arc<[String]> = Arc::from(scanned_files);

        // perf(startup): with the batched Explorer read the snapshot is usually in before the catalog. Applying it before
        // the first frame reaches the same end state as the late path without the transient fallback frame.
        let mut explorer_failed = false;
        let mut early = None;
        let mut open_gate = false;
        if let Some(active) = self.active.as_mut() {
            active.skipped = skipped;
            active.scanned_files = Arc::clone(&scanned_files);
            active.interaction_generation = interaction_generation;
            match &active.explorer {
                ExplorerSlot::Unavailable(snapshot) | ExplorerSlot::Done(snapshot) => {
                    early = Some(Arc::clone(snapshot));
                }
                ExplorerSlot::Pending(handle) => {
                    early = handle.snapshot();
                    if let Some(snapshot) = &early {
                        active.explorer = ExplorerSlot::Done(Arc::clone(snapshot));
                    }
                }
                ExplorerSlot::Failed => explorer_failed = true,
            }
            if early.is_none() && !explorer_failed && initial_path.is_some() {
                // INV-9 (file open): the requested file is presented right away instead of after the snapshot, but
                // navigation/file actions wait for this gate.
                active.owns_order_gate = true;
                open_gate = true;
            }
        }
        if explorer_failed {
            // C#: awaiting a faulted task throws before the first image is requested.
            let error = FolderLoadError::Io(std::io::Error::other("The Explorer order query failed."));
            self.report_load_error(cx, load_id, &error);
            return self.finish_load(cx, load_id);
        }
        if open_gate {
            self.order_gate_open = true;
        }
        let mut order_settled = false;
        if let Some(snapshot) = early {
            self.perf_mark(load_generation, "explorerAwaited", None);
            order_settled = true;
            match try_validate(&snapshot, &scanned_files) {
                Ok(order) => {
                    if cx.catalog.replace_order(&order) {
                        cx.sink
                            .on_order_applied(count_i32(order.len()), cx.catalog.current_index(), false);
                        self.perf_mark(load_generation, "explorerApplied", None);
                        if initial_path.is_none() {
                            resume_path = None;
                        }
                    } else {
                        self.perf_mark(load_generation, "explorerIgnored", None);
                    }
                }
                Err(_) => self.perf_mark(load_generation, "explorerFallback", None),
            }
        }

        if cx.catalog.count() > 0 {
            let resume_index = resume_path.as_deref().map_or(-1, |path| cx.catalog.index_of(path));
            let target_index = if resume_index >= 0 { resume_index } else { 0 };
            cx.catalog.set_current(target_index);
            let presentation_generation = self.deps.clock.current_navigation();
            self.perf_mark(load_generation, "presentStart", None);
            cx.sink.present(target_index, presentation_generation);
            self.perf_mark(load_generation, "presentDone", None);
            // the per-file open probe starts only now, off the first-visual path.
            self.start_probe();
        } else {
            self.deps.clock.next_navigation();
            // tell "no images at all" from "only subfolders" (non-recursive on purpose). A failed listing means
            // "no subfolders known": OnEmpty's plain message is still correct.
            let subfolder_count = self
                .deps
                .file_system
                .enumerate_directories(Path::new(&folder))
                .map_or(0, |directories| directories.len());
            if subfolder_count > 0 {
                cx.sink
                    .on_empty_with_subfolders(&folder, &session, count_i32(subfolder_count));
            } else {
                cx.sink.on_empty(&folder, &session);
            }
        }

        if order_settled {
            return self.finish_load(cx, load_id);
        }

        // Hand-off to the late Explorer order (reload.rs). The presentation generation is read AFTER the first
        // present/empty branch.
        let presentation_generation = self.deps.clock.current_navigation();
        let mut ready = false;
        if let Some(active) = self.active.as_mut() {
            active.presentation_generation = presentation_generation;
            active.phase = LoadPhase::AwaitingOrder;
            if let ExplorerSlot::Pending(handle) = &active.explorer {
                if let Some(snapshot) = handle.snapshot() {
                    active.explorer = ExplorerSlot::Done(snapshot);
                }
            }
            ready = matches!(active.explorer, ExplorerSlot::Done(_));
        }
        if ready {
            return self.apply_late_order(cx);
        }
        FolderLoadUpdate::default()
    }
}
