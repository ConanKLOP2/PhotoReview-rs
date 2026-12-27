//! Port of `PhotoReview.Core/FileActions/PartialDestinationCleanup.cs`: best-effort cleanup for a Copy that failed after possibly creating its
//! destination. The CALLER must only invoke it for a destination this operation created ([`crate::abstractions::CopyCreationProof::destination_created`]):
//! a pre-check that found the path free proves nothing, a foreign file may appear later. `created` is the [`FileStat`] observed right after the copy.

use std::path::Path;

use crate::abstractions::{FileStat, FileSystem};

/// `PartialDestinationCleanup.RemoveIfPartial(fileSystem, destination, sourceSize, created)`.
///
/// Deletes `destination` ONLY while all of these hold, evaluated on ONE `get_file_stat(destination)` result:
/// 1. the stat is `Some` (the file exists);
/// 2. it is provably incomplete: `stat.length < source_size` (STRICT; `source_size` is C# `long`, negative or zero never
///    qualifies; compare without wrapping: `source_size > 0 && stat.length < source_size as u64`);
/// 3. it is still the file this operation created: [`is_same_file`]`(&stat, created)`.
///
/// A complete (equal or longer) file is left for Recovery to judge. Never panics and never reports: a file that cannot
/// be inspected (`get_file_stat` returns `None`) or deleted (`delete` returns `Err`) stays; the caller reports its own
/// original error. Exactly one `get_file_stat` and at most one `delete` call; no other file-system call.
pub fn remove_if_partial(file_system: &dyn FileSystem, destination: &Path, source_size: i64, created: &FileStat) {
    remove_if_partial_with(file_system, destination, source_size, created, || {
        // Best effort (C# `catch (Exception)`): a file that cannot be deleted stays; the caller reports its own
        // original error and the Failed journal line still describes the operation.
        let _ = file_system.delete(destination);
    });
}

/// [`remove_if_partial`] with the caller's own removal, run only when all three conditions hold.
pub fn remove_if_partial_with(
    file_system: &dyn FileSystem,
    destination: &Path,
    source_size: i64,
    created: &FileStat,
    remove: impl FnOnce(),
) {
    // `&FileStat` cannot be null: C# `ArgumentNullException.ThrowIfNull(created)` has no twin.
    // ONE stat: `None` (missing, or the stat itself failed) means "cannot be inspected" => kept.
    let Some(stat) = file_system.get_file_stat(destination) else {
        return;
    };
    // C# order: length check first, then `IsSameFile`, both on the same stat. `source_size > 0` makes the `as u64`
    // cast lossless; the stat length is never cast to a signed type.
    if source_size > 0 && stat.length < source_size as u64 && is_same_file(&stat, created) {
        remove();
    }
}

/// `PartialDestinationCleanup.IsSameFile(now, created)`: `now.length == created.length && now.last_write_utc ==
/// created.last_write_utc`. Exact compare (no rounding allowance: the file was created on its own volume and observed
/// through the same file system; a tolerance would only widen what a replacement can pass as). Also used by
/// `FileActionService` (group copy rollback at C# lines 344 and 364), hence `pub`.
pub fn is_same_file(now: &FileStat, created: &FileStat) -> bool {
    now.length == created.length && now.last_write_utc == created.last_write_utc
}
