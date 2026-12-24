//! One file action over several selected photos (Rust-only: no C# counterpart, multi-select plan S3).
//!
//! [`FileActionService::plan_batch`] fixes the paths, sizes and write times before the user is asked;
//! [`FileActionService::execute_batch_item`] then runs ONE ordinary `execute`/`execute_group` per photo, so the journal
//! holds the same lines as that many single actions (no batch id). There is no way to ask this API for a permanent
//! delete. Threading (R0003): both calls are BLOCKING; the caller runs them on a worker.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::abstractions::FileStat;
use crate::catalog::types::CaptureGroup;
use crate::file_actions::companions::is_companion_path;
use crate::file_actions::errors;
use crate::file_actions::journal_line::{JournalDateTime, JournalGroupMember};
use crate::file_actions::service::{FileActionService, combine, size_of};
use crate::file_actions::types::{
    CaptureGroupActionRequest, CaptureGroupActionResult, FileActionRequest, FileActionResult,
};
use crate::model::FileOperationType;
use crate::sync::CancelToken;
use crate::text::dotnet_path::{
    get_directory_name, get_file_name, get_file_name_without_extension, get_full_path, is_path_rooted,
};
use crate::text::{eq_ignore_case, ignore_case_key};
use crate::time::DateTimeUtc;

/// The least room kept in the Recycle Bin for the sidecars of one photo, also for one that appears after planning.
/// Larger sidecars count with their real size.
pub const SIDECAR_ALLOWANCE_BYTES: u64 = 1024 * 1024;

/// One selected photo: the listed path and, for a capture shown as one entry, its group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchTarget {
    pub source: String,
    pub group: Option<CaptureGroup>,
}

/// A photo that may run, with the files seen while planning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchItem {
    pub target: BatchTarget,
    pub files: Vec<(String, FileStat)>,
}

/// Why a photo is left out of the batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchExclusion {
    /// The photo is gone or cannot be inspected.
    Missing,
    /// Recycle: a file is on a drive without a Recycle Bin.
    NoRecycleBin,
    /// Move, Copy: a file of that name is already at the destination.
    NameTaken,
    /// Move, Copy: an earlier photo of this batch takes the same destination name.
    SameNameInBatch,
}

/// What a batch would do; nothing was changed to build it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchPlan {
    pub operation: FileOperationType,
    pub destination: Option<String>,
    pub items: Vec<BatchItem>,
    /// (listed path, reason), in selection order.
    pub excluded: Vec<(String, BatchExclusion)>,
    /// The listed files of all items; sidecars found by the action itself are not counted.
    pub files: usize,
    pub sidecars_travel: bool,
    /// Recycle: a photo of a volume whose bin cannot hold the batch's files together. Nothing may run then.
    pub bin_overflow: Option<String>,
}

/// How one photo of a batch ended.
#[derive(Debug, Clone, PartialEq)]
pub enum BatchOutcome {
    Single(FileActionResult),
    Group(CaptureGroupActionResult),
    /// A file is no longer what the plan saw: the photo was not touched.
    Changed,
}

/// Why a batch stops before its next photo. [`stop_after`] answers the first five; the others are the caller's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchStop {
    JournalRefused,
    JournalLineLost,
    SourceGone,
    RollbackIncomplete,
    Busy,
    Panicked,
    FolderChanged,
    Cancelled,
}

/// Whether the batch must stop after `outcome`. Every other failure leaves the next photos to run.
pub fn stop_after(outcome: &BatchOutcome) -> Option<BatchStop> {
    let (rejected, refused, persisted, source_gone, rollback_incomplete) = match outcome {
        BatchOutcome::Single(result) => (
            result.rejected,
            result.journal_refused,
            result.journal_persisted,
            !result.succeeded && result.source_removed,
            result.rollback_incomplete,
        ),
        // A group result has no `source_removed`, and `rollback_incomplete` only for carried sidecars: ask the members.
        BatchOutcome::Group(result) => {
            let failed = !result.succeeded;
            // A Delete has no rollback to report an unknown member through, so it counts as gone.
            let recycle = result.operation == FileOperationType::Recycle;
            let source_gone = failed
                && result.operation != FileOperationType::Copy
                && result.members.iter().any(|member| {
                    if member.state_known {
                        !member.source_exists
                    } else {
                        recycle
                    }
                });
            let left_behind = failed
                && result.operation != FileOperationType::Recycle
                && result
                    .members
                    .iter()
                    .any(|member| !member.state_known || member.destination_exists);
            (
                result.rejected,
                result.journal_refused,
                result.journal_persisted,
                source_gone,
                result.rollback_incomplete || left_behind,
            )
        }
        BatchOutcome::Changed => return None,
    };
    if rejected {
        Some(BatchStop::Busy)
    } else if refused {
        Some(BatchStop::JournalRefused)
    } else if !persisted {
        Some(BatchStop::JournalLineLost)
    } else if source_gone {
        Some(BatchStop::SourceGone)
    } else if rollback_incomplete {
        Some(BatchStop::RollbackIncomplete)
    } else {
        None
    }
}

impl FileActionService {
    /// Sorts `targets` into photos that may run and photos left out. Reads only. A cancelled `stop` gives an empty
    /// plan, so that a half-read selection can never run.
    pub fn plan_batch(
        &self,
        targets: Vec<BatchTarget>,
        operation: FileOperationType,
        destination: Option<String>,
        stop: &CancelToken,
    ) -> BatchPlan {
        let carrying = self.carries_sidecars();
        let mut items = Vec::with_capacity(targets.len());
        let mut excluded = Vec::new();
        let mut claimed = HashSet::new();
        for target in targets {
            if stop.is_canceled() {
                items.clear();
                excluded.clear();
                break;
            }
            match self.plan_batch_files(&target, operation, destination.as_deref(), carrying, &mut claimed) {
                Ok(files) => items.push(BatchItem { target, files }),
                Err(reason) => excluded.push((target.source, reason)),
            }
        }
        let files = items.iter().map(|item| item.files.len()).sum();
        let bin_overflow = if operation == FileOperationType::Recycle {
            self.batch_bin_overflow(&items, carrying)
        } else {
            None
        };
        BatchPlan {
            operation,
            destination,
            items,
            excluded,
            files,
            sidecars_travel: carrying,
            bin_overflow,
        }
    }

    /// Compares the stats, then runs `execute`/`execute_group` with `allow_permanent_delete: false`. The action is not
    /// cancellable: a batch stops between photos.
    pub fn execute_batch_item(
        &self,
        operation: FileOperationType,
        destination: Option<&str>,
        item: &BatchItem,
    ) -> BatchOutcome {
        if !self.batch_item_unchanged(item) {
            return BatchOutcome::Changed;
        }
        let cancel = CancelToken::none();
        match &item.target.group {
            Some(group) => {
                let mut request = CaptureGroupActionRequest::new(group.clone(), operation);
                request.destination = destination.map(str::to_owned);
                BatchOutcome::Group(self.execute_group(&request, &cancel))
            }
            None => {
                let mut request = FileActionRequest::new(item.target.source.clone(), operation);
                request.destination = destination.map(str::to_owned);
                BatchOutcome::Single(self.execute(&request, &cancel))
            }
        }
    }

    /// The files of one photo, or why it is left out. `claimed` holds the destination names of the photos before it.
    fn plan_batch_files(
        &self,
        target: &BatchTarget,
        operation: FileOperationType,
        destination: Option<&str>,
        carrying: bool,
        claimed: &mut HashSet<String>,
    ) -> Result<Vec<(String, FileStat)>, BatchExclusion> {
        let (paths, images) = match &target.group {
            Some(group) => (group.paths(), group.image_paths()),
            None => {
                let own = std::slice::from_ref(&target.source);
                (own, own)
            }
        };
        let mut files = Vec::with_capacity(paths.len());
        for path in paths {
            match self.fs.try_get_file_stat(Path::new(path)) {
                Ok(Some(stat)) => files.push((path.clone(), stat)),
                // A missing partner is skipped, as `execute_group` does.
                Ok(None) => {}
                // A sidecar that cannot be inspected never holds up a Delete.
                Err(_) if carrying && operation == FileOperationType::Recycle && is_companion_path(path) => {}
                Err(_) => return Err(BatchExclusion::Missing),
            }
        }
        if !files
            .iter()
            .any(|(path, _)| images.iter().any(|image| eq_ignore_case(image, path)))
        {
            return Err(BatchExclusion::Missing);
        }
        if operation == FileOperationType::Recycle {
            if files.iter().any(|(path, _)| self.lacks_recycle_bin(path)) {
                return Err(BatchExclusion::NoRecycleBin);
            }
            return Ok(files);
        }
        // Without a usable destination there is no name to compare; the action reports that itself.
        let Some(destination) = destination.filter(|destination| !destination.trim().is_empty()) else {
            return Ok(files);
        };
        let mut names = Vec::with_capacity(files.len());
        for (path, stat) in &files {
            let Some(arrival) = arrival_path(path, destination) else {
                continue;
            };
            // An identical sidecar at the destination is skipped by the action, not overwritten.
            if self.fs.file_exists(Path::new(&arrival))
                && !(carrying && is_companion_path(path) && self.same_content(path, stat, &arrival).unwrap_or(false))
            {
                return Err(BatchExclusion::NameTaken);
            }
            names.push(ignore_case_key(&arrival));
        }
        if names.iter().any(|name| claimed.contains(name)) {
            return Err(BatchExclusion::SameNameInBatch);
        }
        claimed.extend(names);
        Ok(files)
    }

    /// The bin of each volume must hold all of the batch's files on it, plus the sidecars that travel.
    fn batch_bin_overflow(&self, items: &[BatchItem], carrying: bool) -> Option<String> {
        let member = |source: &str, size: i64, written: DateTimeUtc| JournalGroupMember {
            source: source.to_owned(),
            destination: None,
            size,
            last_write_utc: JournalDateTime::utc(written),
            permanent: false,
        };
        let sidecars = if carrying {
            self.sidecar_sizes(items)
        } else {
            Vec::new()
        };
        let mut members = Vec::new();
        for (index, item) in items.iter().enumerate() {
            members.extend(
                item.files
                    .iter()
                    .map(|(path, stat)| member(path, size_of(stat), stat.last_write_utc)),
            );
            if let Some(&size) = sidecars.get(index) {
                let room = i64::try_from(size.max(SIDECAR_ALLOWANCE_BYTES)).unwrap_or(i64::MAX);
                members.push(member(&item.target.source, room, DateTimeUtc::MIN));
            }
        }
        errors::first_overflow(&*self.recycle_bin, &members).map(|first| first.source.clone())
    }

    /// Per item, the bytes of the unlisted sidecars beside its images, one listing per folder. A sidecar counts once.
    fn sidecar_sizes(&self, items: &[BatchItem]) -> Vec<u64> {
        let mut folders = HashMap::new();
        let mut counted: HashSet<String> = items
            .iter()
            .flat_map(|item| &item.files)
            .map(|(path, _)| ignore_case_key(path))
            .collect();
        items
            .iter()
            .map(|item| {
                let mut total = 0_u64;
                for (path, _) in item.files.iter().filter(|(path, _)| !is_companion_path(path)) {
                    let folder = get_directory_name(path).unwrap_or_default();
                    let sidecars = folders
                        .entry(ignore_case_key(&folder))
                        .or_insert_with(|| self.list_sidecars(&folder));
                    // `<base>.xmp` and `.acr`, and `<file>.<ext>.xmp`.
                    for stem in [get_file_name_without_extension(path), get_file_name(path)] {
                        for (sidecar, size) in sidecars.get(&ignore_case_key(stem)).into_iter().flatten() {
                            if counted.insert(ignore_case_key(sidecar)) {
                                total = total.saturating_add(*size);
                            }
                        }
                    }
                }
                total
            })
            .collect()
    }

    /// (path, size) of the sidecars of `folder`, by the name they sit beside. Empty when the folder cannot be listed:
    /// the allowance then stands.
    fn list_sidecars(&self, folder: &str) -> HashMap<String, Vec<(String, u64)>> {
        let include = |path: &Path| path.to_str().is_some_and(is_companion_path);
        let listing = self
            .fs
            .enumerate_files_with_stat(Path::new(folder), &include, &mut |_| {})
            .unwrap_or_default();
        let mut by_stem: HashMap<String, Vec<(String, u64)>> = HashMap::new();
        for (path, stat) in listing {
            if let (Some(path), Some(stat)) = (path.to_str(), stat) {
                by_stem
                    .entry(ignore_case_key(get_file_name_without_extension(path)))
                    .or_default()
                    .push((path.to_owned(), stat.length));
            }
        }
        by_stem
    }

    /// Every planned file still has its size and write time, and no partner that was missing has appeared.
    fn batch_item_unchanged(&self, item: &BatchItem) -> bool {
        let stat = |path: &str| self.fs.try_get_file_stat(Path::new(path));
        let same = item
            .files
            .iter()
            .all(|(path, planned)| matches!(stat(path), Ok(Some(now)) if now == *planned));
        same && item.target.group.as_ref().is_none_or(|group| {
            group
                .paths()
                .iter()
                .filter(|path| !item.files.iter().any(|(planned, _)| planned == *path))
                .all(|path| !matches!(stat(path), Ok(Some(_))))
        })
    }
}

/// Where `path` would arrive, resolved as the actions resolve it; `None` when the folder cannot be resolved.
fn arrival_path(path: &str, destination: &str) -> Option<String> {
    let folder = if is_path_rooted(destination) {
        destination.to_owned()
    } else {
        combine(&get_directory_name(path).unwrap_or_default(), destination)
    };
    let folder = get_full_path(&folder).ok()?;
    Some(combine(&folder, get_file_name(path)))
}
