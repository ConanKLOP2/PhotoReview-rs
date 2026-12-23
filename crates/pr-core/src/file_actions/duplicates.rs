//! Port of `PhotoReview.Core/FileActions/DuplicateFinder.cs`: which files "Remove numbered duplicates" / "Remove original
//! duplicates" would recycle. It only DECIDES; the caller recycles. Size groups first (one stat per file), then (Rust only,
//! docs/adr/ADR-D-2026-12-24-duplicate-prefix-split.md) a split by the first [`PREFIX_BYTES`], then content hash, then the
//! naming rule. Blocking per docs/adr/R0003-concurrency.md: prefix and hash are plain closures; the C# `fileSystem == null`
//! branch is not ported (pass the real `PhysicalFileSystem`).

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;

use crate::abstractions::FileSystem;
use crate::catalog::natural_cmp::is_dotnet_digit;
use crate::session::store::sha256;
use crate::sync::{CancelToken, Canceled};
use crate::text::dotnet_path::get_file_name_without_extension;
use crate::text::ignore_case_key;

/// How much of a file the prefix closure of [`find`] reads. Files of at most this size are hashed without it.
pub const PREFIX_BYTES: u64 = 64 * 1024;

/// The prefix closure of [`find`]: the first [`PREFIX_BYTES`] of one file, or bytes that stand for them.
pub type PrefixFn<'a> = dyn FnMut(&str, &CancelToken) -> Result<Vec<u8>, HashFailure> + 'a;

/// Why the caller's hash (or prefix) function failed for one file.
#[derive(Debug)]
pub enum HashFailure {
    /// The operation was canceled (C# `OperationCanceledException`, even one thrown without the token being canceled,
    /// e.g. a linked source). [`find`] stops and returns `Err(Canceled)`.
    Canceled,
    /// The file cannot be hashed and is skipped: C# `IOException`, `UnauthorizedAccessException`, `ArgumentException`
    /// or `NotSupportedException` (a closure maps all four to this). The other files are still compared.
    Unreadable(io::Error),
}

/// `DuplicateFinder.FindAsync(files, removeNumbered, hash, fileSystem, cancellationToken)`, plus `prefix`.
///
/// Returns the files to remove, in this order: content groups in the order their first member was hashed, members of
/// a group in hash order (= input order within a size group). Algorithm:
/// 0. `cancel.check()?` first (even for empty input). `files.is_empty()` => `Ok(vec![])`.
/// 1. De-duplicate `files` OrdinalIgnoreCase keeping the FIRST spelling (the same file listed twice or recased is not its
///    own duplicate). For each path, in order, `cancel.check()?` and then
///    `file_system.get_file_stat(Path::new(path))`: `None` (missing, directory or any stat failure) => skipped; `Some` =>
///    size `stat.length`. Group by exact size in the order sizes first appear; keep only groups with 2 or more files AND
///    at least one member for which `has_numbered_suffix(stem) == remove_numbered` (a group where nobody matches the
///    rule can never yield a removal, so none of its files is hashed).
/// 2. Rust only: in a kept group of files larger than [`PREFIX_BYTES`], for each file in order `cancel.check()?`, then
///    `prefix(path, cancel)` (the first [`PREFIX_BYTES`] of the file; failures as for `hash`). Files whose prefixes differ
///    cannot be identical, so only files that share their prefix with another file, where at least one of those matches
///    the naming rule, go on. The prefix only rules files out: nothing is reported without step 3. `prefix` may return any
///    bytes that are equal exactly when the prefixes are (the app returns a cached digest for an unchanged file).
/// 3. For every remaining file (size groups in order, files in order): `cancel.check()?`, then
///    `hash(path, cancel)`: `Ok(h)` => file joins the content group keyed `"{size}|{h}"` (size in invariant decimal; the key
///    is compared OrdinalIgnoreCase, so hash text `ABC` and `abc` are the same content); `Err(HashFailure::Canceled)` =>
///    return `Err(Canceled)`; `Err(HashFailure::Unreadable(_))` => skip this file.
/// 4. For each content group with 2 or more members (in creation order): `matching` = the members whose
///    `has_numbered_suffix(get_file_name_without_extension(path)) == remove_numbered`. When EVERY member matches, drop
///    the first one of `matching` (the first in input order survives, so a group is never removed completely). Append
///    `matching` to the result.
pub fn find(
    files: &[String],
    remove_numbered: bool,
    prefix: &mut PrefixFn<'_>,
    hash: &mut dyn FnMut(&str, &CancelToken) -> Result<String, HashFailure>,
    file_system: &dyn FileSystem,
    cancel: &CancelToken,
) -> Result<Vec<String>, Canceled> {
    let groups = find_groups(files, remove_numbered, prefix, hash, file_system, cancel)?;
    Ok(groups.into_iter().flat_map(|group| group.remove).collect())
}

/// One set of byte-identical files (C# `DuplicateGroup`): `keep` stay, `remove` are the ones to recycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateGroup {
    pub keep: Vec<String>,
    pub remove: Vec<String>,
}

/// C# `DuplicateFinder.FindGroupsAsync`: the same selection as [`find`] (which is its flattening), but keeps the groups so a
/// caller can confirm a copy that stays still exists before it deletes the others. Only groups with something to remove are
/// returned, in the order of [`find`]; `keep` holds the other members of the content group in hash order.
pub fn find_groups(
    files: &[String],
    remove_numbered: bool,
    prefix: &mut PrefixFn<'_>,
    hash: &mut dyn FnMut(&str, &CancelToken) -> Result<String, HashFailure>,
    file_system: &dyn FileSystem,
    cancel: &CancelToken,
) -> Result<Vec<DuplicateGroup>, Canceled> {
    cancel.check()?;
    if files.is_empty() {
        return Ok(Vec::new());
    }

    // Step 1: one stat per distinct path (first spelling wins), grouped by size in order of first appearance.
    let mut seen: HashSet<String> = HashSet::new();
    let mut size_index: HashMap<u64, usize> = HashMap::new();
    let mut size_groups: Vec<(u64, Vec<&str>)> = Vec::new();
    for path in files {
        if !seen.insert(ignore_case_key(path)) {
            continue;
        }
        cancel.check()?;
        let Some(stat) = file_system.get_file_stat(Path::new(path)) else {
            continue;
        };
        let idx = *size_index.entry(stat.length).or_insert_with(|| {
            size_groups.push((stat.length, Vec::new()));
            size_groups.len() - 1
        });
        size_groups[idx].1.push(path);
    }
    size_groups.retain(|(_, paths)| paths.len() > 1 && paths.iter().any(|p| matches_rule(p, remove_numbered)));

    // Steps 2 and 3: rule out by prefix, then hash what is left of the kept groups; content groups keyed by size AND hash
    // text (ignoring case).
    let mut content_index: HashMap<String, usize> = HashMap::new();
    let mut content_groups: Vec<Vec<&str>> = Vec::new();
    for (size, paths) in &size_groups {
        let split;
        let candidates: &[&str] = if *size > PREFIX_BYTES {
            split = sharing_a_prefix(paths, remove_numbered, prefix, cancel)?;
            &split
        } else {
            paths
        };
        for &path in candidates {
            cancel.check()?;
            match hash(path, cancel) {
                Ok(h) => {
                    let key = ignore_case_key(&format!("{size}|{h}"));
                    let idx = *content_index.entry(key).or_insert_with(|| {
                        content_groups.push(Vec::new());
                        content_groups.len() - 1
                    });
                    content_groups[idx].push(path);
                }
                Err(HashFailure::Canceled) => return Err(Canceled),
                Err(HashFailure::Unreadable(_)) => {}
            }
        }
    }

    // Step 4: naming rule; never remove a whole content group.
    let mut result = Vec::new();
    for group in content_groups.iter().filter(|g| g.len() > 1) {
        let mut matching: Vec<&str> = group
            .iter()
            .copied()
            .filter(|p| matches_rule(p, remove_numbered))
            .collect();
        if matching.len() == group.len() {
            matching.remove(0);
        }
        if matching.is_empty() {
            continue;
        }
        let remove_set: HashSet<String> = matching.iter().map(|p| ignore_case_key(p)).collect();
        result.push(DuplicateGroup {
            keep: group
                .iter()
                .filter(|p| !remove_set.contains(&ignore_case_key(p)))
                .map(|p| (*p).to_owned())
                .collect(),
            remove: matching.into_iter().map(str::to_owned).collect(),
        });
    }
    Ok(result)
}

/// Whether the naming rule of this run selects `path` for removal.
fn matches_rule(path: &str, remove_numbered: bool) -> bool {
    has_numbered_suffix(get_file_name_without_extension(path)) == remove_numbered
}

/// Step 2 of [`find`]: the files of one size group that can still yield a removal, in input order.
fn sharing_a_prefix<'a>(
    paths: &[&'a str],
    remove_numbered: bool,
    prefix: &mut PrefixFn<'_>,
    cancel: &CancelToken,
) -> Result<Vec<&'a str>, Canceled> {
    let mut read = Vec::with_capacity(paths.len());
    // Prefix digest -> (files with it, one of them matches the rule).
    let mut groups: HashMap<[u8; 32], (usize, bool)> = HashMap::new();
    for &path in paths {
        cancel.check()?;
        match prefix(path, cancel) {
            Ok(head) => {
                let digest = sha256(&head);
                let group = groups.entry(digest).or_default();
                group.0 += 1;
                group.1 |= matches_rule(path, remove_numbered);
                read.push((path, digest));
            }
            Err(HashFailure::Canceled) => return Err(Canceled),
            Err(HashFailure::Unreadable(_)) => {}
        }
    }
    Ok(read
        .into_iter()
        .filter(|(_, digest)| groups.get(digest).is_some_and(|&(count, any)| count > 1 && any))
        .map(|(path, _)| path)
        .collect())
}

/// `NumberedPattern` = ` \(\d+\)$` (unanchored at the start) applied to a file stem: the stem ends with a space, `(`, one or
/// more digits, `)`. Same .NET regex rules as `compare::numbered_stem_base`: `\d` = [`is_dotnet_digit`],
/// `$` also matches before one final `'\n'`. Unlike `numbered_stem_base` a `'\n'` earlier in the stem does not matter:
/// `"a\nb (1)"` => true. `"img (1)"` => true, `"img(1)"` => false, `"img (1) "` => false, `" (1)"` => true, `"img (１)"` => true.
pub fn has_numbered_suffix(stem: &str) -> bool {
    let t = stem.strip_suffix('\n').unwrap_or(stem);
    let Some(t) = t.strip_suffix(')') else {
        return false;
    };
    let trimmed = t.trim_end_matches(is_dotnet_digit);
    if trimmed.len() == t.len() {
        return false;
    }
    trimmed.ends_with(" (")
}
