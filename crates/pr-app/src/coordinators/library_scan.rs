//! The scan of the library folders into their index ([`pr_core::library::index`]). Rust-only, no C# counterpart.
//!
//! - a scan runs only when asked, on one worker ([`LibraryScanWorker`]), and waits while the preload is busy;
//! - the files of a folder are listed once, and that listing names the sidecar of each photo; only photos that
//!   [`diff`] calls new or changed are read;
//! - a photo whose EXIF or XMP could not be read stays unread, so no search takes it for unrated, and the next scan
//!   tries again; so does one that is gone once it was read, and none is read after an interrupted listing, which
//!   may have missed its sidecar;
//! - the index of a folder is written when the folder is done, every [`SAVE_EVERY_SECONDS`] within a larger one and
//!   when the scan is stopped, and only if it differs from the stored one;
//! - a scan that was not stopped deletes the indexes of folders outside every library folder. When it also walked and
//!   wrote everything, it deletes those of folders that are gone from below the scanned ones; never while a library
//!   folder that holds them is not there, as [`find_again`] needs them;
//! - `Export` and `Merged` folders, hidden and system folders and folders already walked under another path (a
//!   junction) are left out; a folder the user added is walked whatever it is;
//! - [`find_again`] moves a folder that is not there any more to where the user says it is now. What is new is written
//!   first and `library.json` after it, the old indexes are deleted last: after an interruption the library still
//!   lists the old folder or already the new one, and running it again ends the job.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use pr_core::abstractions::{Clock, FileStat, FileSystem, Log, SkippedKind};
use pr_core::catalog::types::is_supported_with;
use pr_core::edit::export_name::{EXPORT_FOLDER, MERGED_FOLDER};
use pr_core::file_actions::errors::get_path_root;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::collections::CollectionStore;
use pr_core::library::index::{
    FolderListing, LibraryFollow, LibraryStore, ListedPhoto, PhotoRecord, PhotoStamps, SettingsMarks, Shard, Staleness,
    diff, is_within, moved_path, shard_file_name,
};
use pr_core::library::json_store::StoreError;
use pr_core::library::meta::{ExifMeta, XmpMeta};
use pr_core::library::searches::SearchStore;
use pr_core::library::stacks::StackStore;
use pr_core::metadata::{FolderSidecars, LabelNames};
use pr_core::sync::CancelToken;
use pr_core::text::{eq_ignore_case, ignore_case_key};
use pr_core::time::TICKS_PER_SECOND;

use crate::coordinators::metadata_index::{CheckedMetadataSource, GATE_SLICE, PreloadGate};
use crate::coordinators::zoom_detail::{BackgroundRunner, catch_job};

/// How deep below a root the scan goes; the index asks the same when it follows the files.
pub use pr_core::library::index::MAX_DEPTH;
/// How many folders one scan walks.
pub const MAX_FOLDERS: usize = 20_000;
/// A folder that takes longer to read is also written in between.
pub const SAVE_EVERY_SECONDS: i64 = 60;

/// The settings a scan follows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanOptions {
    pub raw_enabled: bool,
    pub webp_heic_enabled: bool,
    /// XMP inside JPEG files is read.
    pub jpeg_xmp: bool,
}

/// What a scan did, so far or in all.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanSummary {
    /// Folders walked.
    pub folders: usize,
    /// Supported photos listed in them.
    pub photos: usize,
    /// Photos found new or changed in the folders walked so far.
    pub to_read: usize,
    /// Of those, read.
    pub read: usize,
    /// Of those, left unread because a read or the listing of their folder failed.
    pub failed: usize,
    /// Photos beyond the limit of one folder.
    pub over_limit: usize,
    /// Folders left out: export or merge output, hidden, system, too deep or walked before.
    pub skipped_folders: usize,
    /// Folders that are missing or could not be listed completely.
    pub unreadable_folders: usize,
    /// Folders whose index could not be read or written.
    pub unsaved_folders: usize,
    /// The scan ended at [`MAX_FOLDERS`].
    pub folder_limit_reached: bool,
    /// The scan was stopped on request.
    pub canceled: bool,
    /// The scan ended on an internal error.
    pub aborted: bool,
}

/// One run over the roots.
struct Run<'a> {
    options: ScanOptions,
    cancel: &'a CancelToken,
    report: &'a mut dyn FnMut(&ScanSummary),
    summary: ScanSummary,
    /// Asked at the first photo that is read.
    names: Option<LabelNames>,
}

/// Walks folders and brings their index up to date.
pub struct LibraryScanner {
    file_system: Arc<dyn FileSystem>,
    source: Arc<dyn CheckedMetadataSource>,
    gate: Arc<dyn PreloadGate>,
    store: Arc<LibraryStore>,
    clock: Arc<dyn Clock>,
    log: Arc<dyn Log>,
}

impl fmt::Debug for LibraryScanner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LibraryScanner").finish_non_exhaustive()
    }
}

impl LibraryScanner {
    pub fn new(
        file_system: Arc<dyn FileSystem>,
        source: Arc<dyn CheckedMetadataSource>,
        gate: Arc<dyn PreloadGate>,
        store: Arc<LibraryStore>,
        clock: Arc<dyn Clock>,
        log: Arc<dyn Log>,
    ) -> Self {
        Self {
            file_system,
            source,
            gate,
            store,
            clock,
            log,
        }
    }

    /// Scans `roots` and the folders below them on the calling thread. `report` hears the counts after each folder and
    /// each photo read.
    pub fn scan(
        &self,
        roots: &[String],
        options: ScanOptions,
        cancel: &CancelToken,
        report: &mut dyn FnMut(&ScanSummary),
    ) -> ScanSummary {
        let mut run = Run {
            options,
            cancel,
            report,
            summary: ScanSummary::default(),
            names: None,
        };
        let mut waiting: VecDeque<(PathBuf, usize)> = roots.iter().map(|root| (PathBuf::from(root), 0)).collect();
        // The index files of the folders walked: they are there, so nothing has to be asked about them.
        let mut walked: HashSet<String> = HashSet::new();
        // The real paths walked, so that a junction cannot make a loop.
        let mut visited: HashSet<String> = HashSet::new();
        while let Some((folder, depth)) = waiting.pop_front() {
            if !self.wait_for_preload(cancel) {
                break;
            }
            let real = match self.file_system.resolve_real_path(&folder) {
                Ok(real) if self.file_system.directory_exists(&folder) => real,
                _ => {
                    run.summary.unreadable_folders += 1;
                    continue;
                }
            };
            if !visited.insert(ignore_case_key(&real.to_string_lossy())) {
                run.summary.skipped_folders += 1;
                continue;
            }
            if run.summary.folders >= MAX_FOLDERS {
                run.summary.folder_limit_reached = true;
                break;
            }
            run.summary.folders += 1;
            walked.extend(folder.to_str().map(shard_file_name));
            let listed = self.scan_folder(&folder, &mut run);
            if cancel.is_canceled() {
                break;
            }
            let walked = self.queue_subfolders(&folder, depth, &mut waiting, &mut run.summary);
            if !(listed && walked) {
                run.summary.unreadable_folders += 1;
            }
            (run.report)(&run.summary);
        }
        // A stop from here on leaves no folder unread.
        run.summary.canceled = cancel.is_canceled();
        self.remove_old_indexes(roots, &walked, &run.summary, cancel);
        run.summary
    }

    /// Deletes the indexes that nothing needs any more; see the module.
    fn remove_old_indexes(
        &self,
        scanned: &[String],
        walked: &HashSet<String>,
        summary: &ScanSummary,
        cancel: &CancelToken,
    ) {
        if cancel.is_canceled() {
            return;
        }
        // A folder that was not listed, or one whose index was not written, may be where the missing photos are now.
        let complete = summary.unreadable_folders == 0 && summary.unsaved_folders == 0 && !summary.folder_limit_reached;
        let scanned = if complete { scanned } else { &[] };
        let files = match self.store.shard_files() {
            Ok(files) => files,
            Err(error) => {
                self.log
                    .warn(&format!("library scan: cannot list the indexes: {error}"));
                return;
            }
        };
        let Some(library) = self.library_roots() else {
            return;
        };
        for file in files {
            let name = file.file_name().and_then(|name| name.to_str());
            if name.is_some_and(|name| walked.contains(name)) {
                continue;
            }
            if !self.wait_for_preload(cancel) {
                return;
            }
            let Ok(Some(shard)) = self.store.read_shard_file(&file) else {
                continue;
            };
            if !self.is_unneeded(&shard.folder, &library, scanned) {
                continue;
            }
            // Asked again under the lock of the index: another window may have added the folder and written it.
            let removed = self.store.delete_shard_file_if(&file, |held| {
                self.library_roots()
                    .is_some_and(|library| self.is_unneeded(&held.folder, &library, scanned))
            });
            match removed {
                Ok(true) => self
                    .log
                    .info(&format!("library scan: removed the index of {}", shard.folder)),
                Ok(false) => {}
                Err(error) => self.log.warn(&format!(
                    "library scan: cannot remove the index of {}: {error}",
                    shard.folder
                )),
            }
        }
    }

    /// The library folders; `None` when there is none or they cannot be read, and then no index is deleted.
    fn library_roots(&self) -> Option<Vec<String>> {
        match self.store.roots() {
            Ok(roots) => (!roots.is_empty()).then_some(roots),
            Err(error) => {
                self.log
                    .warn(&format!("library scan: cannot read the library folders: {error}"));
                None
            }
        }
    }

    /// Whether the index of `folder` can go: no library folder holds it, or it is gone from below one of `scanned`
    /// while every folder of the two lists that holds it is there.
    fn is_unneeded(&self, folder: &str, library: &[String], scanned: &[String]) -> bool {
        if !library.iter().any(|root| is_within(folder, root)) {
            return true;
        }
        let exists = |path: &str| self.file_system.directory_exists(Path::new(path));
        // The folder first, then the ones above it: a drive that goes away in between keeps the index.
        scanned.iter().any(|root| is_within(folder, root))
            && !exists(folder)
            && scanned
                .iter()
                .chain(library)
                .filter(|root| is_within(folder, root))
                .all(|root| exists(root.as_str()))
    }

    /// `false` when the scan was stopped.
    fn wait_for_preload(&self, cancel: &CancelToken) -> bool {
        while !cancel.is_canceled() {
            if self.gate.wait_idle(GATE_SLICE) {
                return !cancel.is_canceled();
            }
        }
        false
    }

    /// `false` when the folders in `folder` could not be listed.
    fn queue_subfolders(
        &self,
        folder: &Path,
        depth: usize,
        waiting: &mut VecDeque<(PathBuf, usize)>,
        summary: &mut ScanSummary,
    ) -> bool {
        let mut children = match self.file_system.enumerate_directories(folder) {
            Ok(children) => children,
            Err(error) => {
                self.log
                    .warn(&format!("library scan: cannot list {}: {error}", folder.display()));
                return false;
            }
        };
        children.sort();
        for child in children {
            let output = child
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| eq_ignore_case(name, EXPORT_FOLDER) || eq_ignore_case(name, MERGED_FOLDER));
            if output || depth >= MAX_DEPTH {
                summary.skipped_folders += 1;
                continue;
            }
            match self.file_system.is_hidden_or_system(&child) {
                Ok(false) => waiting.push_back((child, depth + 1)),
                Ok(true) => summary.skipped_folders += 1,
                Err(_) => summary.unreadable_folders += 1,
            }
        }
        true
    }

    /// Brings the index of one folder up to date. `false` when its files could not be listed completely.
    fn scan_folder(&self, folder: &Path, run: &mut Run<'_>) -> bool {
        // A path that is no `String` cannot be stored, and its lossy form may name another folder.
        let Some(name) = folder.to_str() else {
            return false;
        };
        // Before the listing, so that what the app changes from here on is noticed when the index is written.
        let old = self.store.read_shard(name);
        let (listing, sidecars) = match list_folder(self.file_system.as_ref(), folder, run.options) {
            Ok(listed) => listed,
            Err(error) => {
                self.log.warn(&format!("library scan: cannot list {name}: {error}"));
                return false;
            }
        };
        let complete = !listing.interrupted;
        // Stopped while listing: nothing was read, the stored index stays.
        if run.cancel.is_canceled() {
            return complete;
        }
        let old = match old {
            Ok(old) => old,
            Err(error) => {
                self.log
                    .warn(&format!("library scan: cannot read the index of {name}: {error}"));
                run.summary.unsaved_folders += 1;
                return complete;
            }
        };
        let marks = SettingsMarks {
            jpeg_xmp: run.options.jpeg_xmp,
        };
        let plan = diff(old.as_ref(), &listing, marks);
        run.summary.photos += listing.photos.len();
        run.summary.over_limit += plan.over_limit;
        run.summary.to_read += plan.read.len();
        // A complete listing has seen whatever the app moved.
        let stale = match &old {
            Some(old) if !complete => old.stale,
            _ => Staleness::default(),
        };
        let mut dirty = match &old {
            Some(old) => old.marks != marks || old.stale != stale || old.photos != plan.records,
            None => !plan.records.is_empty(),
        };
        let seen = old.as_ref().map_or(0, |old| old.changes);
        drop(old);
        let mut shard = Shard {
            folder: name.to_owned(),
            marks,
            stale,
            changes: seen,
            photos: plan.records,
        };
        let mut saved_at = self.clock.utc_now().ticks();
        // A sidecar the listing missed would be taken for none, and its photo for unrated.
        let reads = if complete {
            plan.read
        } else {
            run.summary.failed += plan.read.len();
            Vec::new()
        };
        for index in reads {
            if !self.wait_for_preload(run.cancel) {
                break;
            }
            let Some(record) = shard.photos.get_mut(index) else {
                continue;
            };
            let sidecar = sidecars.get(record.name()).map(PathBuf::as_path);
            if self.read_photo(folder, record, sidecar, run) {
                run.summary.read += 1;
                dirty = true;
            } else {
                run.summary.failed += 1;
            }
            (run.report)(&run.summary);
            let now = self.clock.utc_now().ticks();
            if dirty && now.saturating_sub(saved_at) >= SAVE_EVERY_SECONDS * TICKS_PER_SECOND {
                // A failed write is tried again, and counted, at the end of the folder.
                dirty = !self.save(&shard, seen);
                saved_at = now;
            }
        }
        if dirty && !self.save(&shard, seen) {
            run.summary.unsaved_folders += 1;
        }
        complete
    }

    fn save(&self, shard: &Shard, seen: u32) -> bool {
        match self.store.write_scan(shard, seen) {
            Ok(()) => true,
            Err(error) => {
                self.log.warn(&format!(
                    "library scan: cannot write the index of {}: {error}",
                    shard.folder
                ));
                false
            }
        }
    }

    /// Fills `record` when both reads succeed and the photo is still there; otherwise it stays unread.
    fn read_photo(&self, folder: &Path, record: &mut PhotoRecord, sidecar: Option<&Path>, run: &mut Run<'_>) -> bool {
        let names = run.names.get_or_insert_with(|| self.source.stored_label_names());
        let read = read_record(
            self.file_system.as_ref(),
            self.source.as_ref(),
            folder,
            record,
            sidecar,
            names,
            run.options.jpeg_xmp,
        );
        match read {
            Ok(()) => true,
            Err(error) => {
                self.log.warn(&format!(
                    "library scan: cannot read {}: {error}",
                    folder.join(record.name()).display()
                ));
                false
            }
        }
    }
}

/// The photos of `folder` with their stamps, and the sidecar of each that shows one, by name. Opens no file.
pub(crate) fn list_folder(
    file_system: &dyn FileSystem,
    folder: &Path,
    options: ScanOptions,
) -> std::io::Result<(FolderListing, HashMap<String, PathBuf>)> {
    let mut interrupted = false;
    // Every file: which sidecar a photo shows depends on names that are no photos.
    let files = file_system.enumerate_files_with_stat(folder, &|_| true, &mut |entry| {
        interrupted |= entry.kind == SkippedKind::ListingInterrupted;
    })?;
    let stats: HashMap<&str, Option<FileStat>> = files
        .iter()
        .filter_map(|(path, stat)| Some((path.file_name()?.to_str()?, *stat)))
        .collect();
    let folder_sidecars = FolderSidecars::new(stats.keys().copied());
    let mut photos = Vec::new();
    let mut sidecars = HashMap::new();
    for (name, stat) in &stats {
        if !is_supported_with(name, options.raw_enabled, options.webp_heic_enabled) {
            continue;
        }
        let sidecar = folder_sidecars.sidecar_of(name);
        if let Some(sidecar) = sidecar {
            sidecars.insert((*name).to_owned(), folder.join(sidecar));
        }
        let stamps = match (*stat, sidecar.map(|side| stats.get(side).copied().flatten())) {
            (Some(file), None) => Some(PhotoStamps { file, sidecar: None }),
            (Some(file), Some(Some(side))) => Some(PhotoStamps {
                file,
                sidecar: Some(side),
            }),
            _ => None,
        };
        photos.push(ListedPhoto {
            name: (*name).to_owned(),
            stamps,
        });
    }
    Ok((FolderListing { photos, interrupted }, sidecars))
}

/// Reads the photo of `record` in `folder` into it. After an error, also when the photo is gone once it was read,
/// `record` stays as it was.
pub(crate) fn read_record(
    file_system: &dyn FileSystem,
    source: &dyn CheckedMetadataSource,
    folder: &Path,
    record: &mut PhotoRecord,
    sidecar: Option<&Path>,
    names: &LabelNames,
    embedded: bool,
) -> std::io::Result<()> {
    let path = folder.join(record.name());
    let Some(photo) = path.to_str() else {
        return Err(std::io::ErrorKind::InvalidInput.into());
    };
    let (exif, xmp) = catch_job(
        || -> std::io::Result<(Option<ExifMeta>, XmpMeta)> {
            let exif = source.try_exif(photo)?;
            let xmp = source.try_xmp(photo, sidecar, names, embedded)?;
            // A drive that went away in between may read as "no EXIF", and stamps would keep that for good.
            if !file_system.file_exists(&path) {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            Ok((exif, xmp))
        },
        |message| Err(std::io::Error::other(message)),
    )?;
    record.set_read(exif.as_ref(), &xmp);
    Ok(())
}

/// What the worker reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanEvent {
    Progress(ScanSummary),
    /// The last report of a scan; another one may be started from here on.
    Finished(ScanSummary),
}

/// The one scan that may run. Owned by the UI thread; dropping it stops the scan.
pub struct LibraryScanWorker {
    scanner: Arc<LibraryScanner>,
    runner: Arc<dyn BackgroundRunner>,
    busy: Arc<AtomicBool>,
    cancel: CancelToken,
    /// What the app changed and the index does not hold yet.
    follow: Option<Arc<LibraryFollow>>,
}

impl fmt::Debug for LibraryScanWorker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LibraryScanWorker")
            .field("running", &self.is_running())
            .finish_non_exhaustive()
    }
}

impl Drop for LibraryScanWorker {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl LibraryScanWorker {
    /// `runner` decides the priority of the scan: give it one that runs below normal
    /// (`pr_platform_win::thread_priority::LowPriorityRunner`), so that it does not compete with the viewer.
    pub fn new(scanner: Arc<LibraryScanner>, runner: Arc<dyn BackgroundRunner>) -> Self {
        Self {
            scanner,
            runner,
            busy: Arc::default(),
            cancel: CancelToken::new(),
            follow: None,
        }
    }

    /// From here on a scan first writes what `follow` still holds: written after it, a moved photo would make the
    /// record the scan has just read unread again.
    pub fn set_follow(&mut self, follow: Arc<LibraryFollow>) {
        self.follow = Some(follow);
    }

    /// Scans `roots` in the background; `report` is called on the worker thread. `false`, and nothing happens, while a
    /// scan runs, also a stopped one that has not ended: two would write the same files.
    pub fn start(
        &mut self,
        roots: Vec<String>,
        options: ScanOptions,
        report: impl Fn(ScanEvent) + Send + 'static,
    ) -> bool {
        if self.busy.swap(true, Ordering::SeqCst) {
            return false;
        }
        self.cancel = CancelToken::new();
        let cancel = self.cancel.clone();
        let scanner = Arc::clone(&self.scanner);
        let busy = Arc::clone(&self.busy);
        let follow = self.follow.clone();
        self.runner.run(
            "library-scan",
            Box::new(move || {
                let summary = catch_job(
                    || {
                        if let Some(follow) = &follow {
                            follow.flush();
                        }
                        scanner.scan(&roots, options, &cancel, &mut |summary| {
                            report(ScanEvent::Progress(*summary));
                        })
                    },
                    |message| {
                        scanner.log.warn(&format!("library scan ended: {message}"));
                        ScanSummary {
                            aborted: true,
                            ..ScanSummary::default()
                        }
                    },
                );
                busy.store(false, Ordering::SeqCst);
                report(ScanEvent::Finished(summary));
            }),
        );
        true
    }

    /// Asks the scan to stop: it reads no further photo and writes what it has.
    pub fn stop(&self) {
        self.cancel.cancel();
    }

    pub fn is_running(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }
}

/// Whether a library folder can be reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootState {
    Online,
    /// Its drive or share cannot be reached.
    Offline,
    /// The drive is there, the folder is not.
    Gone,
}

/// Asks the disk or the network, which can take long for a share that is gone: never on the UI thread.
pub fn probe_root(file_system: &dyn FileSystem, root: &str) -> RootState {
    if file_system.directory_exists(Path::new(root)) {
        return RootState::Online;
    }
    match get_path_root(root) {
        Some(volume) if !volume.is_empty() && file_system.directory_exists(Path::new(&volume)) => RootState::Gone,
        _ => RootState::Offline,
    }
}

/// How many photos of a folder are looked for before it is taken to be the one at another place.
pub const FIND_SAMPLE: usize = 20;

/// What [`find_again`] did. Only [`FindOutcome::Moved`] changed anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindOutcome {
    Moved,
    /// The old folder is there, so nothing has to be found.
    StillThere,
    /// The new path is no folder.
    NotAFolder,
    /// One of the two lies inside the other.
    Overlaps,
    /// The index holds no photo of the old folder to compare with.
    NothingToCompare,
    /// Fewer than 80 % of the sampled photos are in the new folder with their name and size.
    Refused {
        found: usize,
        sampled: usize,
    },
}

/// The files of the library that name folders.
#[derive(Clone, Copy)]
pub struct FindStores<'a> {
    pub file_system: &'a dyn FileSystem,
    pub library: &'a LibraryStore,
    pub collections: &'a CollectionStore,
    pub stacks: Option<&'a StackStore>,
    pub searches: &'a SearchStore,
}

impl fmt::Debug for FindStores<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FindStores").finish_non_exhaustive()
    }
}

/// The folder `old` of the library is now `new`. Edits and versions of the photos need no rewrite: they are found
/// again by the picture. Never on the UI thread.
pub fn find_again(stores: FindStores<'_>, old: &str, new: &str) -> Result<FindOutcome, StoreError> {
    let FindStores {
        file_system,
        library,
        collections,
        stacks,
        searches,
    } = stores;
    if file_system.directory_exists(Path::new(old)) {
        return Ok(FindOutcome::StillThere);
    }
    if !file_system.directory_exists(Path::new(new)) {
        return Ok(FindOutcome::NotAFolder);
    }
    if is_within(new, old) || is_within(old, new) {
        return Ok(FindOutcome::Overlaps);
    }

    let mut under: Vec<PathBuf> = Vec::new();
    // (new folder, name, size)
    let mut known: Vec<(String, String, u64)> = Vec::new();
    for file in library.shard_files()? {
        let Ok(Some(shard)) = library.read_shard_file(&file) else {
            continue;
        };
        let Some(folder) = moved_path(&shard.folder, old, new) else {
            continue;
        };
        under.push(file);
        known.extend(
            shard
                .photos
                .iter()
                .filter(|record| !record.is_unread() || record.size() > 0)
                .map(|record| (folder.clone(), record.name().to_owned(), record.size())),
        );
    }
    let sampled = known.len().min(FIND_SAMPLE);
    if sampled == 0 {
        return Ok(FindOutcome::NothingToCompare);
    }
    // Spread over the whole folder, not its first names.
    let found = (0..sampled)
        .filter_map(|at| known.get(at.saturating_mul(known.len()) / sampled))
        .filter(|(folder, name, size)| {
            file_system
                .get_file_stat(&Path::new(folder).join(name))
                .is_some_and(|stat| stat.length == *size)
        })
        .count();
    if found * 5 < sampled * 4 {
        return Ok(FindOutcome::Refused { found, sampled });
    }
    drop(known);

    copy_indexes(library, &under, old, new)?;
    let mut moves = PathKeyMap::new();
    for collection in collections.load()? {
        for member in collection.members {
            if let Some(moved) = moved_path(&member, old, new) {
                moves.insert(member, moved);
            }
        }
    }
    collections.follow(&moves)?;
    if let Some(stacks) = stacks {
        move_stacks(stacks, old, new)?;
    }
    searches.move_folder(old, new)?;
    library.move_roots(old, new)?;
    // A scan in another window may have taken a copy for one outside the library before the move was written. A
    // failure only loses a cache.
    let _ = copy_indexes(library, &under, old, new);
    for file in &under {
        // One that stays is under no root, so no search reads it.
        let _ = library.delete_shard_file(file);
    }
    Ok(FindOutcome::Moved)
}

/// The stack members under `old` are now under `new`. A damaged or newer file of stacks stays as it is and does not
/// hold the folder back: it could not be changed by a later run either.
fn move_stacks(stacks: &StackStore, old: &str, new: &str) -> Result<(), StoreError> {
    let moved = stacks.load().and_then(|list| {
        let moves: PathKeyMap = list
            .into_iter()
            .flat_map(|stack| stack.members)
            .filter_map(|member| moved_path(&member, old, new).map(|moved| (member, moved)))
            .collect();
        stacks.follow(&moves)
    });
    match moved {
        Err(StoreError::Damaged | StoreError::Newer) => Ok(()),
        other => other,
    }
}

/// Writes the indexes in `files`, of folders under `old`, for the same folders under `new`.
fn copy_indexes(library: &LibraryStore, files: &[PathBuf], old: &str, new: &str) -> Result<(), StoreError> {
    for file in files {
        let Ok(Some(mut shard)) = library.read_shard_file(file) else {
            continue;
        };
        let Some(folder) = moved_path(&shard.folder, old, new) else {
            continue;
        };
        // An index that is there already is newer than the one that moves.
        if library.read_shard(&folder)?.is_none() {
            shard.folder = folder;
            library.write_shard(&shard)?;
        }
    }
    Ok(())
}
