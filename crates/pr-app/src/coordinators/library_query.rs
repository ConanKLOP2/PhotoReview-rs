//! Runs a saved filter over the folder index ([`pr_core::library::index`]). Rust-only, no C# counterpart.
//!
//! - first the stored indexes of the folders under the roots are judged, one at a time, so no photo is opened and no
//!   photo folder is listed; more than [`MAX_RESULTS`] hits end the query;
//! - hits under a root or in a folder that is not there are only counted, and do not count against that limit;
//! - a folder that is indexed under two paths (a junction) is searched once, under its real path when that is one of
//!   them, so that one file is never two hits; the hits of both indexes are taken, as a scan brings only one of them up
//!   to date;
//! - then each folder with a hit is listed once: photos that are gone are dropped, those whose size or time changed
//!   (or whose sidecar did) are read again, RAW+JPEG pairs are formed from the listing, and the query is asked again,
//!   so that a batch never gets half a pair or a value that no longer holds;
//! - a photo that was not read is never a hit, also when the query does not look at its values;
//! - a photo that changed outside the app and did not match before is found only after the next scan.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_core::abstractions::{FileSystem, Log};
use pr_core::catalog::capture_groups;
use pr_core::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension, is_supported_with};
use pr_core::edit::store::{EditBook, EditStore};
use pr_core::library::collections::CollectionStore;
use pr_core::library::index::{LibraryStore, PhotoRecord, Shard, is_within};
use pr_core::library::json_store::StoreError;
use pr_core::library::meta::{CaptureDay, PhotoMeta};
use pr_core::library::query::{CollectionIndex, PhotoFacts, Query};
use pr_core::library::view::MatchState;
use pr_core::metadata::LabelNames;
use pr_core::model::RawPairMode;
use pr_core::sync::CancelToken;
use pr_core::text::ignore_case_key;

use crate::coordinators::library_scan::{ScanOptions, list_folder, read_record};
use crate::coordinators::metadata_index::{CheckedMetadataSource, GATE_SLICE, PreloadGate};

/// The most photos one query returns; a RAW+JPEG pair is one.
pub const MAX_RESULTS: usize = 20_000;

/// What to look for, and where.
#[derive(Debug, Clone)]
pub struct LibraryQueryRequest {
    pub query: Query,
    /// Only these folders and the ones below them, as far as a root holds them. `None`: the whole library.
    pub folders: Option<Vec<String>>,
    pub options: ScanOptions,
    /// Without `options.raw_enabled` no pairs are formed, as in the folder view.
    pub pair_mode: RawPairMode,
    /// The local calendar day, for "the last N days".
    pub today: CaptureDay,
}

/// One file of a hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundFile {
    /// The full path.
    pub path: String,
    /// Read from the file as it is now; `Pending` when that failed.
    pub meta: PhotoMeta,
}

/// One photo the query matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundPhoto {
    /// The file that stands for the photo; its values decided the query.
    pub file: FoundFile,
    /// The other image of a RAW+JPEG pair.
    pub partner: Option<FoundFile>,
}

impl FoundPhoto {
    /// Every image of the photo, the one that stands for it first.
    pub fn files(&self) -> impl Iterator<Item = &FoundFile> {
        std::iter::once(&self.file).chain(self.partner.as_ref())
    }
}

/// The hits, by folder and name, and what is not among them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryQueryResult {
    pub photos: Vec<FoundPhoto>,
    /// The label names the values were read with, for
    /// [`MetadataIndex::fill`](crate::coordinators::metadata_index::MetadataIndex::fill).
    pub names: LabelNames,
    /// Photos whose values are not known: never read, or changed and not readable now.
    pub not_read: usize,
    /// Read photos for which a rule has no answer (an edit that cannot be told).
    pub undecided: usize,
    /// Read photos a text rule could not look at: their index was made before it held texts.
    pub without_texts: usize,
    /// Hits of the stored index whose files are gone.
    pub missing: usize,
    /// Hits of the stored index under a root that is not there now.
    pub offline: usize,
    /// Folders with hits that could not be listed completely; their hits are left out.
    pub unreadable_folders: usize,
    /// Index files that could not be read; their folders were not searched.
    pub unreadable_indexes: usize,
}

/// Why a query gave no result.
#[derive(Debug)]
pub enum LibraryQueryError {
    Canceled,
    /// More than [`MAX_RESULTS`]: the search has to be narrowed.
    TooManyResults,
    /// `library.json` could not be read.
    Roots(StoreError),
    /// The query asks about edits and `edits.json` could not be read.
    Edits(StoreError),
    /// The query asks about a collection and `collections.json` could not be read.
    Collections(StoreError),
    /// The index folder could not be listed.
    Index(std::io::Error),
}

/// What the rules need besides the photo itself.
struct Context<'a> {
    request: &'a LibraryQueryRequest,
    edits: Option<EditBook>,
    collections: Option<CollectionIndex>,
}

enum Verdict {
    Hit,
    Miss,
    NotRead,
    Undecided,
    WithoutTexts,
}

impl Context<'_> {
    /// `record` is the one of the file that stands for the photo.
    fn judge(&self, members: &[&str], record: &PhotoRecord) -> Verdict {
        let meta = (!record.is_unread()).then(|| record.meta());
        let facts = PhotoFacts {
            members,
            meta: meta.as_ref(),
            edits: self.edits.as_ref(),
            collections: self.collections.as_ref(),
        };
        match self.request.query.matches(&facts, self.request.today) {
            MatchState::NoMatch => Verdict::Miss,
            _ if meta.is_none() => Verdict::NotRead,
            MatchState::Match => Verdict::Hit,
            MatchState::Pending if self.request.query.searches_texts() && !record.has_texts() => Verdict::WithoutTexts,
            MatchState::Pending => Verdict::Undecided,
        }
    }

    fn pair_mode(&self) -> RawPairMode {
        if self.request.options.raw_enabled {
            self.request.pair_mode
        } else {
            RawPairMode::Separate
        }
    }

    /// The photos that the files `names` of one folder make up: for each, the name that stands for it first, then the
    /// other one of a pair.
    fn photos_of<'n>(&self, names: &[&'n str]) -> Vec<(&'n str, Option<&'n str>)> {
        let mode = self.pair_mode();
        let mut partner_of: HashMap<String, (String, String)> = HashMap::new();
        if mode != RawPairMode::Separate {
            let owned: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
            for group in capture_groups::build(&owned, None) {
                let Ok(first) = group.get_representative_path(mode) else {
                    continue;
                };
                let Some(second) = group.image_paths().iter().find(|path| path.as_str() != first) else {
                    continue;
                };
                partner_of.insert(first.to_owned(), (first.to_owned(), second.clone()));
                partner_of.insert(second.clone(), (first.to_owned(), second.clone()));
            }
        }
        let by_name: HashMap<&str, &'n str> = names.iter().map(|name| (*name, *name)).collect();
        let mut done: HashSet<&str> = HashSet::new();
        let mut photos = Vec::new();
        for &name in names {
            let photo = match partner_of.get(name) {
                Some((first, second)) => match (by_name.get(first.as_str()), by_name.get(second.as_str())) {
                    (Some(&first), Some(&second)) => (first, Some(second)),
                    _ => (name, None),
                },
                None => (name, None),
            };
            if done.insert(photo.0) {
                photos.push(photo);
            }
        }
        photos
    }

    /// Adds what a second index of the same folder says.
    fn merge(&self, kept: &mut ShardHits, other: ShardHits) {
        // Both count the same photos.
        kept.not_read = kept.not_read.max(other.not_read);
        kept.undecided = kept.undecided.max(other.undecided);
        kept.without_texts = kept.without_texts.max(other.without_texts);
        match (&mut kept.found, other.found) {
            (Some(found), Some(more)) => {
                found.records.extend(more.records);
                found.photos = self.photos_of(&unique_names(&found.records)).len();
            }
            (None, more) => kept.found = more,
            (Some(_), None) => {}
        }
    }
}

/// What one stored index says about the query.
struct ShardHits {
    found: Option<Candidates>,
    not_read: usize,
    undecided: usize,
    without_texts: usize,
}

impl ShardHits {
    fn photos(&self) -> usize {
        self.found.as_ref().map_or(0, |found| found.photos)
    }
}

/// What the stored indexes of one real folder say.
struct RealFolder {
    /// The path it is listed under.
    folder: String,
    /// Whether that is the real path itself.
    is_real: bool,
    hits: ShardHits,
}

/// The hits of one folder, waiting for its listing.
struct Candidates {
    folder: String,
    /// How many photos they are.
    photos: usize,
    /// Of every file of those photos; a file that two indexes hold is in it twice.
    records: Vec<PhotoRecord>,
}

/// The file names of `records`, each once.
fn unique_names(records: &[PhotoRecord]) -> Vec<&str> {
    let mut seen = HashSet::new();
    records
        .iter()
        .map(PhotoRecord::name)
        .filter(|name| seen.insert(ignore_case_key(name)))
        .collect()
}

/// One folder has one key, whether or not its path ends in a separator.
fn real_key(path: &str) -> String {
    ignore_case_key(path.trim_end_matches(['\\', '/']))
}

fn full_path(folder: &str, name: &str) -> String {
    Path::new(folder).join(name).to_string_lossy().into_owned()
}

/// Runs saved filters over the folder index. Every call reads files; none belongs on the UI thread.
pub struct LibraryQueryRunner {
    file_system: Arc<dyn FileSystem>,
    source: Arc<dyn CheckedMetadataSource>,
    gate: Arc<dyn PreloadGate>,
    store: Arc<LibraryStore>,
    edits: Arc<EditStore>,
    collections: Arc<CollectionStore>,
    log: Arc<dyn Log>,
}

impl fmt::Debug for LibraryQueryRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LibraryQueryRunner").finish_non_exhaustive()
    }
}

impl LibraryQueryRunner {
    pub fn new(
        file_system: Arc<dyn FileSystem>,
        source: Arc<dyn CheckedMetadataSource>,
        gate: Arc<dyn PreloadGate>,
        store: Arc<LibraryStore>,
        edits: Arc<EditStore>,
        collections: Arc<CollectionStore>,
        log: Arc<dyn Log>,
    ) -> Self {
        Self {
            file_system,
            source,
            gate,
            store,
            edits,
            collections,
            log,
        }
    }

    /// Runs `request` on the calling thread. Writes no file of the library.
    pub fn run(
        &self,
        request: &LibraryQueryRequest,
        cancel: &CancelToken,
    ) -> Result<LibraryQueryResult, LibraryQueryError> {
        let needs = request.query.needs();
        let context = Context {
            request,
            edits: needs
                .edits
                .then(|| self.edits.load())
                .transpose()
                .map_err(LibraryQueryError::Edits)?,
            collections: needs
                .collections
                .then(|| self.collections.load())
                .transpose()
                .map_err(LibraryQueryError::Collections)?
                .map(|collections| CollectionIndex::new(&collections)),
        };
        let roots = self.store.roots().map_err(LibraryQueryError::Roots)?;
        let mut result = LibraryQueryResult::default();
        let candidates = self.search_indexes(&context, &roots, cancel, &mut result)?;
        if !candidates.is_empty() {
            result.names = self.source.stored_label_names();
        }
        for folder in candidates {
            self.check_folder(&context, &roots, folder, cancel, &mut result)?;
        }
        // A pair that is one no longer counts twice.
        if result.photos.len() > MAX_RESULTS {
            return Err(LibraryQueryError::TooManyResults);
        }
        result
            .photos
            .sort_by_cached_key(|photo| ignore_case_key(&photo.file.path));
        Ok(result)
    }

    /// The hits by the stored values.
    fn search_indexes(
        &self,
        context: &Context<'_>,
        roots: &[String],
        cancel: &CancelToken,
        result: &mut LibraryQueryResult,
    ) -> Result<Vec<Candidates>, LibraryQueryError> {
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        // Whether each root is there, asked once and only when an index under it has to know.
        let mut root_online: Vec<Option<bool>> = vec![None; roots.len()];
        let mut folders_hit: Vec<RealFolder> = Vec::new();
        let mut by_real_path: HashMap<String, usize> = HashMap::new();
        let mut hits = 0_usize;
        for file in self.store.shard_files().map_err(LibraryQueryError::Index)? {
            if cancel.is_canceled() {
                return Err(LibraryQueryError::Canceled);
            }
            let shard = match self.store.read_shard_file(&file) {
                Ok(Some(shard)) => shard,
                Ok(None) => continue,
                Err(error) => {
                    self.log
                        .warn(&format!("library search: cannot read {}: {error}", file.display()));
                    result.unreadable_indexes += 1;
                    continue;
                }
            };
            let folders = context.request.folders.as_deref();
            let wanted = roots.iter().any(|root| is_within(&shard.folder, root))
                && folders.is_none_or(|folders| folders.iter().any(|folder| is_within(&shard.folder, folder)));
            if !wanted {
                continue;
            }
            let folder = shard.folder.clone();
            let online = roots
                .iter()
                .zip(&mut root_online)
                .filter(|(root, _)| is_within(&folder, root))
                .any(|(root, online)| {
                    *online.get_or_insert_with(|| self.file_system.directory_exists(Path::new(root)))
                });
            let found = self.search_shard(context, shard);
            if !online {
                result.offline += found.photos();
                result.not_read += found.not_read;
                result.undecided += found.undecided;
                result.without_texts += found.without_texts;
                continue;
            }
            // The index of a folder that was deleted or renamed stays.
            if !self.file_system.directory_exists(Path::new(&folder)) {
                result.missing += found.photos();
                continue;
            }
            let real = match self.file_system.resolve_real_path(Path::new(&folder)) {
                Ok(real) => real_key(&real.to_string_lossy()),
                // It may be a second path of another folder here: its hits could be copies that are none.
                Err(error) => {
                    self.log
                        .warn(&format!("library search: cannot resolve {folder}: {error}"));
                    if found.found.is_some() {
                        result.unreadable_folders += 1;
                    }
                    continue;
                }
            };
            let is_real = real == real_key(&folder);
            match by_real_path.get(&real).and_then(|&at| folders_hit.get_mut(at)) {
                Some(kept) => {
                    if is_real && !kept.is_real {
                        kept.is_real = true;
                        kept.folder = folder;
                    }
                    let before = kept.hits.photos();
                    context.merge(&mut kept.hits, found);
                    hits = hits.saturating_sub(before).saturating_add(kept.hits.photos());
                }
                None => {
                    hits = hits.saturating_add(found.photos());
                    by_real_path.insert(real, folders_hit.len());
                    folders_hit.push(RealFolder {
                        folder,
                        is_real,
                        hits: found,
                    });
                }
            }
            if hits > MAX_RESULTS {
                return Err(LibraryQueryError::TooManyResults);
            }
        }
        let mut candidates = Vec::new();
        for RealFolder { folder, hits, .. } in folders_hit {
            result.not_read += hits.not_read;
            result.undecided += hits.undecided;
            result.without_texts += hits.without_texts;
            candidates.extend(hits.found.map(|found| Candidates { folder, ..found }));
        }
        Ok(candidates)
    }

    fn search_shard(&self, context: &Context<'_>, mut shard: Shard) -> ShardHits {
        let options = context.request.options;
        // Read with the other JPEG setting, the values of a JPEG may not be the ones it shows now.
        let outdated = shard.marks.jpeg_xmp != options.jpeg_xmp;
        shard
            .photos
            .retain(|record| is_supported_with(record.name(), options.raw_enabled, options.webp_heic_enabled));
        for record in &mut shard.photos {
            if outdated && extension_in(JPEG_EXTENSIONS, get_extension(record.name())) {
                record.set_unread();
            }
        }
        let records: HashMap<&str, &PhotoRecord> = shard.photos.iter().map(|record| (record.name(), record)).collect();
        let names: Vec<&str> = shard.photos.iter().map(PhotoRecord::name).collect();
        let mut hits = 0;
        let mut not_read = 0;
        let mut undecided = 0;
        let mut without_texts = 0;
        let mut kept = Vec::new();
        for (first, second) in context.photos_of(&names) {
            let Some(&record) = records.get(first) else {
                continue;
            };
            let paths: Vec<String> = std::iter::once(first)
                .chain(second)
                .map(|name| full_path(&shard.folder, name))
                .collect();
            let members: Vec<&str> = paths.iter().map(String::as_str).collect();
            match context.judge(&members, record) {
                Verdict::Hit => {
                    hits += 1;
                    kept.extend(
                        std::iter::once(first)
                            .chain(second)
                            .filter_map(|name| records.get(name).map(|&record| record.clone())),
                    );
                }
                Verdict::Miss => {}
                Verdict::NotRead => not_read += 1,
                Verdict::Undecided => undecided += 1,
                Verdict::WithoutTexts => without_texts += 1,
            }
        }
        ShardHits {
            found: (hits > 0).then(|| Candidates {
                folder: shard.folder.clone(),
                photos: hits,
                records: kept,
            }),
            not_read,
            undecided,
            without_texts,
        }
    }

    /// Asks the query again about the hits of one folder, as its files are now.
    fn check_folder(
        &self,
        context: &Context<'_>,
        roots: &[String],
        candidates: Candidates,
        cancel: &CancelToken,
        result: &mut LibraryQueryResult,
    ) -> Result<(), LibraryQueryError> {
        self.wait_for_preload(cancel)?;
        let folder = PathBuf::from(&candidates.folder);
        if !self.file_system.directory_exists(&folder) {
            let online = roots
                .iter()
                .filter(|root| is_within(&candidates.folder, root))
                .any(|root| self.file_system.directory_exists(Path::new(root)));
            if online {
                result.missing += candidates.photos;
            } else {
                result.offline += candidates.photos;
            }
            return Ok(());
        }
        let options = context.request.options;
        // A sidecar that an interrupted listing missed would be taken for none.
        let (listing, sidecars) = match list_folder(self.file_system.as_ref(), &folder, options) {
            Ok(listed) if !listed.0.interrupted => listed,
            _ => {
                self.log
                    .warn(&format!("library search: cannot list {}", candidates.folder));
                result.unreadable_folders += 1;
                return Ok(());
            }
        };
        let mut stored: HashMap<String, Vec<&PhotoRecord>> = HashMap::new();
        for record in &candidates.records {
            stored.entry(ignore_case_key(record.name())).or_default().push(record);
        }
        let listed: HashMap<&str, _> = listing
            .photos
            .iter()
            .map(|photo| (photo.name.as_str(), photo.stamps))
            .collect();
        let mut names: Vec<&str> = listed.keys().copied().collect();
        names.sort_unstable();

        let wanted = candidates
            .records
            .iter()
            .map(|record| ignore_case_key(record.name()))
            .collect::<HashSet<_>>();
        let mut seen: HashSet<String> = HashSet::new();
        for (first, second) in context.photos_of(&names) {
            let members: Vec<&str> = std::iter::once(first).chain(second).collect();
            let keys: Vec<String> = members.iter().map(|name| ignore_case_key(name)).collect();
            if !keys.iter().any(|key| wanted.contains(key)) {
                continue;
            }
            seen.extend(keys);

            let mut records = Vec::with_capacity(members.len());
            for &name in &members {
                let stamps = listed.get(name).copied().flatten();
                let current = stored
                    .get(&ignore_case_key(name))
                    .into_iter()
                    .flatten()
                    .find(|record| !record.is_unread() && stamps.is_some_and(|stamps| record.matches(&stamps)))
                    // A text rule reads a file whose stored values lack the texts.
                    .filter(|record| record.has_texts() || !context.request.query.searches_texts());
                let record = match current {
                    Some(&record) => record.clone(),
                    None => {
                        let mut record = PhotoRecord::unread(name.to_owned(), stamps);
                        // Without stamps nothing tells which file the values would be of.
                        if stamps.is_some() {
                            self.wait_for_preload(cancel)?;
                            let read = read_record(
                                self.file_system.as_ref(),
                                self.source.as_ref(),
                                &folder,
                                &mut record,
                                sidecars.get(name).map(PathBuf::as_path),
                                &result.names,
                                options.jpeg_xmp,
                            );
                            if let Err(error) = read {
                                self.log.warn(&format!(
                                    "library search: cannot read {}: {error}",
                                    full_path(&candidates.folder, name)
                                ));
                            }
                        }
                        record
                    }
                };
                records.push(record);
            }

            let paths: Vec<String> = members.iter().map(|name| full_path(&candidates.folder, name)).collect();
            let member_paths: Vec<&str> = paths.iter().map(String::as_str).collect();
            let Some(representative) = records.first() else {
                continue;
            };
            match context.judge(&member_paths, representative) {
                Verdict::Hit => {
                    let mut files = paths.into_iter().zip(&records).map(|(path, record)| FoundFile {
                        path,
                        meta: record.meta(),
                    });
                    if let Some(file) = files.next() {
                        let partner = files.next();
                        result.photos.push(FoundPhoto { file, partner });
                    }
                }
                Verdict::Miss => {}
                Verdict::NotRead => result.not_read += 1,
                Verdict::Undecided => result.undecided += 1,
                Verdict::WithoutTexts => result.without_texts += 1,
            }
        }
        // A photo of which no file is listed any more.
        result.missing += context
            .photos_of(&unique_names(&candidates.records))
            .into_iter()
            .filter(|&(first, second)| {
                std::iter::once(first)
                    .chain(second)
                    .all(|name| !seen.contains(&ignore_case_key(name)))
            })
            .count();
        Ok(())
    }

    fn wait_for_preload(&self, cancel: &CancelToken) -> Result<(), LibraryQueryError> {
        while !cancel.is_canceled() {
            if self.gate.wait_idle(GATE_SLICE) && !cancel.is_canceled() {
                return Ok(());
            }
        }
        Err(LibraryQueryError::Canceled)
    }
}
