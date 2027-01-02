//! Rust-only (no C# counterpart): what an import would copy and where.
//!
//! [`scan_source`] lists the card or folder; [`plan_import`] names every copy. Nothing here writes. Files of one name
//! stem in one source folder (a RAW, its JPEG, their sidecars) are one unit: they go to the same folder and, when a
//! name is taken, get the same suffix. A file is "already there" only when its bytes are equal, never by name and size.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::Path;

use serde_json::{Map, Value};

use crate::abstractions::{FileSystem, ReadSeek};
use crate::catalog::types::{WEBP_HEIC_EXTENSIONS, extension_in, get_extension, is_supported_with_raw};
use crate::file_actions::companions::is_sidecar_owning_raw;
use crate::file_actions::service::is_inside_folder;
use crate::sync::CancelToken;
use crate::text::dotnet_path::{get_directory_name, get_file_name, trim_ending_directory_separator};
use crate::text::{eq_ignore_case, ignore_case_key};
use crate::time::DateTimeUtc;

pub const VIDEO_EXTENSIONS: &[&str] = &[".mp4", ".mov", ".m4v", ".avi", ".mts", ".m2ts", ".3gp", ".mkv", ".wmv"];

/// The sidecars that go with a photo of their name.
const SIDECAR_EXTENSIONS: &[&str] = &[".xmp", ".acr"];
/// Deeper folders are reported, not listed.
const MAX_DEPTH: usize = 32;
/// The last suffix tried for a taken name.
const MAX_SUFFIX: u32 = 9999;
const COMPARE_BUFFER: usize = 1 << 20;

/// A photo or video an import copies.
#[must_use]
pub fn is_media(path: &str) -> bool {
    let extension = get_extension(path);
    is_supported_with_raw(path, true)
        || is_sidecar_owning_raw(path)
        || extension_in(WEBP_HEIC_EXTENSIONS, extension)
        || extension_in(VIDEO_EXTENSIONS, extension)
}

#[must_use]
pub fn is_video(path: &str) -> bool {
    extension_in(VIDEO_EXTENSIONS, get_extension(path))
}

fn is_sidecar(path: &str) -> bool {
    extension_in(SIDECAR_EXTENSIONS, get_extension(path))
}

/// Which dated folder under the destination a photo goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DateScheme {
    /// Straight into the destination.
    None,
    /// `yyyy-MM-dd`.
    #[default]
    Day,
    /// `yyyy\yyyy-MM-dd`.
    YearDay,
}

impl DateScheme {
    pub const ALL: [Self; 3] = [Self::None, Self::Day, Self::YearDay];

    fn code(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Day => "day",
            Self::YearDay => "year-day",
        }
    }
}

/// What `import-settings.json` holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportSettings {
    /// `""` until one was chosen.
    pub destination: String,
    pub date_scheme: DateScheme,
    pub subfolders: bool,
    pub verify: bool,
}

impl Default for ImportSettings {
    fn default() -> Self {
        Self {
            destination: String::new(),
            date_scheme: DateScheme::Day,
            subfolders: true,
            verify: true,
        }
    }
}

impl ImportSettings {
    /// From the fields of the file; a missing or wrong field takes its default.
    #[must_use]
    pub fn from_fields(fields: &Map<String, Value>) -> Self {
        let default = Self::default();
        let flag = |name: &str, default: bool| fields.get(name).and_then(Value::as_bool).unwrap_or(default);
        let scheme = fields.get("dateScheme").and_then(Value::as_str);
        Self {
            destination: fields
                .get("destination")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            date_scheme: DateScheme::ALL
                .into_iter()
                .find(|known| Some(known.code()) == scheme)
                .unwrap_or(default.date_scheme),
            subfolders: flag("subfolders", default.subfolders),
            verify: flag("verify", default.verify),
        }
    }

    /// Puts the values into the fields of the file; fields it does not know stay.
    pub fn write_fields(&self, fields: &mut Map<String, Value>) {
        fields.insert("destination".to_owned(), self.destination.clone().into());
        fields.insert("dateScheme".to_owned(), self.date_scheme.code().into());
        fields.insert("subfolders".to_owned(), self.subfolders.into());
        fields.insert("verify".to_owned(), self.verify.into());
    }
}

/// One file the scan saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    pub path: String,
    pub folder: String,
    pub size: u64,
    pub modified: DateTimeUtc,
    /// Below a sub-folder of the source.
    pub nested: bool,
}

/// What is under a source folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceScan {
    pub root: String,
    pub files: Vec<SourceFile>,
    /// Folders not listed on purpose: links, hidden or system folders, too deep.
    pub skipped: Vec<String>,
    /// Folders or files that could not be read, with the reason.
    pub unreadable: Vec<(String, String)>,
}

impl SourceScan {
    /// Count and total size of the photos and videos an import with or without sub-folders takes.
    #[must_use]
    pub fn candidates(&self, subfolders: bool) -> (usize, u64) {
        self.files
            .iter()
            .filter(|file| (subfolders || !file.nested) && is_media(&file.path))
            .fold((0, 0), |(count, bytes), file| {
                (count + 1, bytes.saturating_add(file.size))
            })
    }

    /// The files that are no photo or video, by lower-case extension.
    #[must_use]
    pub fn not_media(&self) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for file in self.files.iter().filter(|file| !is_media(&file.path)) {
            *counts
                .entry(get_extension(&file.path).to_ascii_lowercase())
                .or_default() += 1;
        }
        counts
    }
}

fn join(folder: &str, name: &str) -> String {
    if folder.ends_with(['\\', '/']) {
        format!("{folder}{name}")
    } else {
        format!("{folder}\\{name}")
    }
}

fn real_path(fs: &dyn FileSystem, path: &str) -> io::Result<String> {
    let real = fs.resolve_real_path(Path::new(path))?;
    Ok(trim_ending_directory_separator(&real.to_string_lossy()).to_owned())
}

/// Neither hidden, system, nor a link out of `parent`.
fn is_plain_folder(fs: &dyn FileSystem, parent: &str, child: &str) -> io::Result<bool> {
    if fs.is_hidden_or_system(Path::new(child))? {
        return Ok(false);
    }
    // A link resolves to somewhere else than its name under the real parent.
    let expected = join(&real_path(fs, parent)?, get_file_name(child));
    Ok(eq_ignore_case(&real_path(fs, child)?, &expected))
}

/// Lists `root` without following links or entering hidden or system folders. The root itself is not asked for its
/// attributes: a drive root is hidden and system. `Err` when the root cannot be listed; `Ok(None)` when cancelled.
pub fn scan_source(fs: &dyn FileSystem, root: &str, cancel: &CancelToken) -> io::Result<Option<SourceScan>> {
    let mut scan = SourceScan {
        root: root.to_owned(),
        ..SourceScan::default()
    };
    let mut open = vec![(root.to_owned(), 0_usize)];
    while let Some((folder, depth)) = open.pop() {
        if cancel.is_canceled() {
            return Ok(None);
        }
        let mut interrupted = Vec::new();
        let listed = fs.enumerate_files_with_stat(Path::new(&folder), &|_| true, &mut |entry| {
            interrupted.push((entry.path.to_string_lossy().into_owned(), entry.reason));
        });
        scan.unreadable.append(&mut interrupted);
        match listed {
            Ok(mut files) => {
                files.sort_by(|a, b| a.0.cmp(&b.0));
                for (path, stat) in files {
                    let Some(path) = path.to_str().map(str::to_owned) else {
                        scan.unreadable
                            .push((path.to_string_lossy().into_owned(), "name is not valid text".to_owned()));
                        continue;
                    };
                    match stat {
                        Some(stat) => scan.files.push(SourceFile {
                            path,
                            folder: folder.clone(),
                            size: stat.length,
                            modified: stat.last_write_utc,
                            nested: depth > 0,
                        }),
                        None => scan.unreadable.push((path, "cannot be inspected".to_owned())),
                    }
                }
            }
            Err(error) if depth == 0 => return Err(error),
            Err(error) => scan.unreadable.push((folder.clone(), error.to_string())),
        }
        let children = match fs.enumerate_directories(Path::new(&folder)) {
            Ok(mut children) => {
                // The last one pushed is listed first.
                children.sort();
                children.reverse();
                children
            }
            Err(error) if depth == 0 => return Err(error),
            Err(error) => {
                scan.unreadable.push((folder.clone(), error.to_string()));
                continue;
            }
        };
        for child in children {
            let Some(child) = child.to_str().map(str::to_owned) else {
                scan.unreadable.push((
                    child.to_string_lossy().into_owned(),
                    "name is not valid text".to_owned(),
                ));
                continue;
            };
            let followed = if depth >= MAX_DEPTH {
                Ok(false)
            } else {
                is_plain_folder(fs, &folder, &child)
            };
            match followed {
                Ok(true) => open.push((child, depth + 1)),
                Ok(false) => scan.skipped.push(child),
                Err(error) => scan.unreadable.push((child, error.to_string())),
            }
        }
    }
    Ok(Some(scan))
}

/// Why a destination cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestinationProblem {
    /// Not a full path.
    NotAbsolute,
    /// The source itself or a folder under it: the import would write to the card.
    InsideSource,
}

/// # Errors
/// The first [`DestinationProblem`] found; a path that cannot be resolved counts as inside the source.
pub fn check_destination(fs: &dyn FileSystem, source: &str, destination: &str) -> Result<(), DestinationProblem> {
    use crate::text::dotnet_path::is_path_fully_qualified;
    if !is_path_fully_qualified(destination) {
        return Err(DestinationProblem::NotAbsolute);
    }
    let (Ok(source), Ok(destination)) = (real_path(fs, source), real_path(fs, destination)) else {
        return Err(DestinationProblem::InsideSource);
    };
    if eq_ignore_case(&source, &destination) || is_inside_folder(&destination, &source) {
        return Err(DestinationProblem::InsideSource);
    }
    Ok(())
}

/// Why one file was not copied, or its copy cannot be trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportFailure {
    /// A file needed to decide or verify could not be read.
    Read(String),
    /// The photo is at the destination with another sidecar, which is kept.
    SidecarDiffers,
    NoFreeName,
    /// The copy was refused or failed; the message of the file actions.
    Copy(String),
    /// The copy is not equal to its source; it is left at this path.
    Differs(String),
    /// The copy was made but could not be compared with its source; it is left at `copy`.
    Unverified {
        copy: String,
        error: String,
    },
    /// Equal to another source file whose copy failed.
    DuplicateOfFailed,
    /// A sidecar left on the source because its photo was not copied: alone it would be an orphan, or go to another
    /// photo of the name.
    PhotoFailed,
    /// The source folder is no longer there.
    SourceGone,
}

/// One copy to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanItem {
    pub source: String,
    pub folder: String,
    pub name: String,
    pub size: u64,
    /// The name differs from the source name.
    pub renamed: bool,
    /// For a sidecar: the earlier `copies` of its unit's photos and videos, without which it is not copied.
    pub needs: Vec<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportPlan {
    pub copies: Vec<PlanItem>,
    pub already_there: usize,
    /// Source files equal to one that `copies[index]` copies.
    pub duplicates: Vec<(String, usize)>,
    pub failed: Vec<(String, ImportFailure)>,
    /// Files left on the source, by lower-case extension (`""` without one).
    pub not_copied: BTreeMap<String, usize>,
    /// Photos and videos in sub-folders that an import without sub-folders leaves out.
    pub left_in_subfolders: usize,
    /// Photos and videos dated by their file time.
    pub used_file_time: usize,
    /// Total size of `copies`.
    pub bytes: u64,
}

/// Whether the two files hold the same bytes.
///
/// # Errors
/// Either file cannot be inspected or read.
pub fn same_bytes(fs: &dyn FileSystem, first: &str, second: &str) -> io::Result<bool> {
    let length = |path: &str| -> io::Result<u64> {
        fs.try_get_file_stat(Path::new(path))?
            .map(|stat| stat.length)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, path.to_owned()))
    };
    if length(first)? != length(second)? {
        return Ok(false);
    }
    let mut first = fs.open_read_shared(Path::new(first), COMPARE_BUFFER)?;
    let mut second = fs.open_read_shared(Path::new(second), COMPARE_BUFFER)?;
    let mut one = vec![0_u8; COMPARE_BUFFER];
    let mut other = vec![0_u8; COMPARE_BUFFER];
    loop {
        let read = fill(first.as_mut(), &mut one)?;
        if read != fill(second.as_mut(), &mut other)? || one[..read] != other[..read] {
            return Ok(false);
        }
        if read == 0 {
            return Ok(true);
        }
    }
}

/// Reads until `buffer` is full or the stream ends.
fn fill(stream: &mut dyn ReadSeek, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match stream.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Splits a name into its unit stem and the rest: `IMG.CR2.xmp` is `IMG` + `.CR2.xmp`.
fn split_name(name: &str) -> (&str, &str) {
    let mut end = name.len() - get_extension(name).len();
    if is_sidecar(name) && is_media(&name[..end]) {
        end -= get_extension(&name[..end]).len();
    }
    name.split_at(end)
}

fn suffixed(name: &str, number: u32) -> String {
    if number < 2 {
        return name.to_owned();
    }
    let (stem, rest) = split_name(name);
    format!("{stem}-{number}{rest}")
}

/// The files of one name stem in one source folder.
struct Unit {
    media: Vec<usize>,
    sidecars: Vec<usize>,
}

impl Unit {
    fn members(&self) -> impl Iterator<Item = usize> + '_ {
        self.media.iter().chain(&self.sidecars).copied()
    }
}

/// Groups the photos and videos with their sidecars; what belongs to none is counted.
fn units(scan: &SourceScan, subfolders: bool, not_copied: &mut BTreeMap<String, usize>) -> Vec<Unit> {
    let mut units: BTreeMap<(String, String), Unit> = BTreeMap::new();
    let mut by_name: HashMap<(String, String), (String, String)> = HashMap::new();
    let listed = |file: &&SourceFile| subfolders || !file.nested;
    for (index, file) in scan.files.iter().enumerate().filter(|(_, file)| listed(file)) {
        if !is_media(&file.path) {
            continue;
        }
        let name = get_file_name(&file.path);
        let folder = ignore_case_key(&file.folder);
        let key = (folder.clone(), ignore_case_key(split_name(name).0));
        by_name.insert((folder, ignore_case_key(name)), key.clone());
        units
            .entry(key)
            .or_insert_with(|| Unit {
                media: Vec::new(),
                sidecars: Vec::new(),
            })
            .media
            .push(index);
    }
    for (index, file) in scan.files.iter().enumerate().filter(|(_, file)| listed(file)) {
        if is_media(&file.path) {
            continue;
        }
        let name = get_file_name(&file.path);
        let extension = get_extension(name);
        let owner = is_sidecar(name)
            .then(|| {
                let folder = ignore_case_key(&file.folder);
                let base = ignore_case_key(&name[..name.len() - extension.len()]);
                // `<file>.<ext>.xmp` first, then `<stem>.xmp`.
                by_name
                    .get(&(folder.clone(), base.clone()))
                    .cloned()
                    .or(Some((folder, base)))
            })
            .flatten();
        match owner.and_then(|key| units.get_mut(&key)) {
            Some(unit) => unit.sidecars.push(index),
            None => *not_copied.entry(extension.to_ascii_lowercase()).or_default() += 1,
        }
    }
    units.into_values().collect()
}

/// What a destination folder holds or is going to hold.
#[derive(Default)]
struct Folder {
    /// By name key: `None` on disk, `Some(i)` the copy `i` of this plan.
    names: HashMap<String, Option<usize>>,
    /// Stem keys of the photos, videos and sidecars among `names`.
    stems: HashSet<String>,
}

impl Folder {
    fn add(&mut self, name: &str, copy: Option<usize>) {
        if is_media(name) || is_sidecar(name) {
            self.stems.insert(ignore_case_key(split_name(name).0));
        }
        self.names.insert(ignore_case_key(name), copy);
    }

    fn list(fs: &dyn FileSystem, path: &str) -> io::Result<Self> {
        let mut folder = Self::default();
        if fs.directory_exists(Path::new(path)) {
            for file in fs.enumerate_files(Path::new(path), "*")? {
                folder.add(get_file_name(&file.to_string_lossy()), None);
            }
        }
        Ok(folder)
    }
}

#[derive(Clone, Copy)]
enum Target {
    Free,
    Same(Option<usize>),
    Differs,
}

fn date_folder(destination: &str, scheme: DateScheme, taken: DateTimeUtc) -> String {
    let (year, month, day) = taken.date();
    let date = format!("{year:04}-{month:02}-{day:02}");
    match scheme {
        DateScheme::None => destination.to_owned(),
        DateScheme::Day => join(destination, &date),
        DateScheme::YearDay => join(&join(destination, &format!("{year:04}")), &date),
    }
}

/// Names every copy of `scan` under `settings.destination`. `capture_date` is the camera's wall-clock time of a
/// photo, `None` when unknown; then `to_local` of the file time is used. Reads files; `None` when cancelled.
pub fn plan_import(
    fs: &dyn FileSystem,
    scan: &SourceScan,
    settings: &ImportSettings,
    capture_date: &dyn Fn(&str) -> Option<DateTimeUtc>,
    to_local: &dyn Fn(DateTimeUtc) -> DateTimeUtc,
    cancel: &CancelToken,
) -> Option<ImportPlan> {
    let mut plan = ImportPlan {
        left_in_subfolders: scan
            .candidates(true)
            .0
            .saturating_sub(scan.candidates(settings.subfolders).0),
        ..ImportPlan::default()
    };
    let mut folders: HashMap<String, Folder> = HashMap::new();
    let destination = settings.destination.as_str();
    for unit in units(scan, settings.subfolders, &mut plan.not_copied) {
        if cancel.is_canceled() {
            return None;
        }
        let folder = if settings.date_scheme == DateScheme::None {
            destination.to_owned()
        } else {
            // One date for the unit: the RAW's when it has one.
            let primary = unit
                .media
                .iter()
                .find(|&&index| is_sidecar_owning_raw(&scan.files[index].path))
                .or_else(|| unit.media.first());
            let Some(&primary) = primary else { continue };
            let file = &scan.files[primary];
            let taken = capture_date(&file.path).unwrap_or_else(|| {
                plan.used_file_time += unit.media.len();
                to_local(file.modified)
            });
            date_folder(destination, settings.date_scheme, taken)
        };
        place(fs, scan, &unit, &folder, &mut folders, &mut plan);
    }
    Some(plan)
}

/// Adds the copies of one unit, under the first suffix at which no other photo has one of its names.
fn place(
    fs: &dyn FileSystem,
    scan: &SourceScan,
    unit: &Unit,
    folder: &str,
    folders: &mut HashMap<String, Folder>,
    plan: &mut ImportPlan,
) {
    let fail = |plan: &mut ImportPlan, failure: &ImportFailure| {
        for index in unit.members() {
            plan.failed.push((scan.files[index].path.clone(), failure.clone()));
        }
    };
    let key = ignore_case_key(folder);
    if !folders.contains_key(&key) {
        match Folder::list(fs, folder) {
            Ok(listed) => {
                folders.insert(key.clone(), listed);
            }
            Err(error) => return fail(plan, &ImportFailure::Read(error.to_string())),
        }
    }
    let Some(state) = folders.get_mut(&key) else { return };
    'suffix: for number in 1..=MAX_SUFFIX {
        let mut targets = Vec::new();
        for index in unit.members() {
            let file = &scan.files[index];
            let name = suffixed(get_file_name(&file.path), number);
            let target = match state.names.get(&ignore_case_key(&name)).copied() {
                None => Target::Free,
                Some(copy) => {
                    let other = copy.map_or_else(|| join(folder, &name), |copy| plan.copies[copy].source.clone());
                    match same_bytes(fs, &file.path, &other) {
                        Ok(true) => Target::Same(copy),
                        Ok(false) => Target::Differs,
                        Err(error) => return fail(plan, &ImportFailure::Read(error.to_string())),
                    }
                }
            };
            targets.push((index, name, target));
        }
        let (media, sidecars) = targets.split_at(unit.media.len());
        if media.iter().any(|(.., target)| matches!(target, Target::Differs)) {
            continue 'suffix;
        }
        let none_there = !media.iter().any(|(.., target)| matches!(target, Target::Same(_)));
        // A stem another shot holds: the app would pair the two, or give one the other's sidecar.
        if none_there
            && media
                .iter()
                .any(|(_, name, _)| state.stems.contains(&ignore_case_key(split_name(name).0)))
        {
            continue 'suffix;
        }
        let all_there = media.iter().all(|(.., target)| matches!(target, Target::Same(_)));
        if !all_there && sidecars.iter().any(|(.., target)| matches!(target, Target::Differs)) {
            continue 'suffix;
        }
        // Of the photos and videos, which come first in `targets`: the file and the copy that brings it, `None` for one
        // that is at the destination already.
        let mut media_copies: Vec<(&str, Option<usize>)> = Vec::new();
        for (position, (index, name, target)) in targets.into_iter().enumerate() {
            let file = &scan.files[index];
            let medium = position < unit.media.len();
            match target {
                Target::Free => {
                    let renamed = name != get_file_name(&file.path);
                    state.add(&name, Some(plan.copies.len()));
                    plan.bytes = plan.bytes.saturating_add(file.size);
                    let held_by = if medium {
                        media_copies.push((&file.path, Some(plan.copies.len())));
                        Vec::new()
                    } else {
                        sidecar_needs(&file.path, &media_copies)
                    };
                    plan.copies.push(PlanItem {
                        source: file.path.clone(),
                        folder: folder.to_owned(),
                        name,
                        size: file.size,
                        renamed,
                        needs: held_by,
                    });
                }
                Target::Same(None) => {
                    if medium {
                        media_copies.push((&file.path, None));
                    }
                    plan.already_there += 1;
                }
                Target::Same(Some(copy)) => {
                    if medium {
                        media_copies.push((&file.path, Some(copy)));
                    }
                    plan.duplicates.push((file.path.clone(), copy));
                }
                Target::Differs => plan.failed.push((file.path.clone(), ImportFailure::SidecarDiffers)),
            }
        }
        return;
    }
    fail(plan, &ImportFailure::NoFreeName);
}

/// The copies the sidecar at `path` waits for: `<name>.<ext>.xmp` waits for that file only, `<stem>.xmp` and `.acr` for
/// the RAW of the shot, which owns them; without either, for every photo and video.
fn sidecar_needs(path: &str, media: &[(&str, Option<usize>)]) -> Vec<usize> {
    let name = get_file_name(path);
    let base = name.rsplit_once('.').map_or(name, |(base, _)| base);
    let mut owners: Vec<_> = media
        .iter()
        .filter(|(medium, _)| eq_ignore_case(get_file_name(medium), base))
        .collect();
    if owners.is_empty() {
        owners = media
            .iter()
            .filter(|(medium, _)| is_sidecar_owning_raw(medium))
            .collect();
    }
    if owners.is_empty() {
        owners = media.iter().collect();
    }
    owners.iter().filter_map(|(_, copy)| *copy).collect()
}

/// The nearest folder of `path` that exists, for the free-space question.
#[must_use]
pub fn existing_ancestor(fs: &dyn FileSystem, path: &str) -> Option<String> {
    let mut folder = Some(path.to_owned());
    while let Some(current) = folder {
        if fs.directory_exists(Path::new(&current)) {
            return Some(current);
        }
        folder = get_directory_name(&current);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_suffix_goes_on_the_stem_of_photo_and_sidecar() {
        assert_eq!(suffixed("IMG_1.CR2", 1), "IMG_1.CR2");
        assert_eq!(suffixed("IMG_1.CR2", 2), "IMG_1-2.CR2");
        assert_eq!(suffixed("IMG_1.xmp", 3), "IMG_1-3.xmp");
        assert_eq!(suffixed("IMG_1.CR2.xmp", 2), "IMG_1-2.CR2.xmp");
        assert_eq!(suffixed("a.b.jpg", 2), "a.b-2.jpg");
    }

    #[test]
    fn the_settings_keep_unknown_fields_and_read_back() {
        let mut fields = Map::new();
        fields.insert("later".to_owned(), 1.into());
        let settings = ImportSettings {
            destination: r"D:\Photos".to_owned(),
            date_scheme: DateScheme::YearDay,
            subfolders: false,
            verify: false,
        };
        settings.write_fields(&mut fields);
        assert_eq!(ImportSettings::from_fields(&fields), settings);
        assert_eq!(fields.get("later"), Some(&Value::from(1)));
        assert_eq!(ImportSettings::from_fields(&Map::new()), ImportSettings::default());
    }
}
