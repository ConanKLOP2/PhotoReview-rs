//! Rust-only (no C# counterpart): the stored faces and names.
//!
//! `faces.json` holds the consent and the persons; one shard per photo folder holds the faces of its photos, by file
//! name. Both are [`JsonStore`] files. On top of that:
//!
//! - nothing is written, and no folder is made, until the user consents;
//! - every write holds `faces.lock` and then checks that the store is enabled and still in the epoch the caller started
//!   in, so a scan in another window cannot write after "delete all";
//! - "delete all" raises the epoch; a shard of another epoch, left over because it could not be deleted, is never read;
//! - a damaged or newer file is left as it is, until "delete all".
//!
//! Every call may read or write; none belongs on the UI thread.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::cluster::{People, Person, SAME_PERSON, Tag};
use super::{Embedding, overlap};
use crate::abstractions::{FileStat, FileSystem};
use crate::library::index::shard_file_name;
use crate::library::json_store::{DEFAULT_LOCK_WAIT, JsonStore, StoreError, lock_file};
use crate::text::{eq_ignore_case, path_eq_ignore_case};

const VERSION: u64 = 1;
const MAX_BYTES: u64 = 64 * 1024 * 1024;
const INDEX_NAME: &str = "faces.json";
const LOCK_NAME: &str = "faces.lock";

/// Overlap and similarity at which a face of a changed file is the one stored before.
const SAME_PLACE: f32 = 0.3;
/// Similarity that is enough by itself: the picture was turned or cropped.
const SAME_FACE: f32 = 0.8;

/// What the detector and the recogniser found, in pixels of the upright picture they saw.
#[derive(Debug, Clone, PartialEq)]
pub struct FoundFace {
    /// x, y, width, height.
    pub rect: [i32; 4],
    pub points: [[i32; 2]; 5],
    pub embedding: Embedding,
}

/// The result of looking at one photo.
#[derive(Debug, Clone)]
pub struct ScannedPhoto {
    /// File name without the folder.
    pub name: String,
    /// Size and time of the file that was looked at.
    pub stat: FileStat,
    /// Id of the recogniser.
    pub model: String,
    pub faces: Vec<FoundFace>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredFace {
    #[serde(rename = "b")]
    pub rect: [i32; 4],
    #[serde(rename = "p")]
    pub points: [[i32; 2]; 5],
    #[serde(rename = "e")]
    pub embedding: Embedding,
    #[serde(flatten)]
    pub tag: Tag,
}

/// The faces of one photo; a photo without faces has a record too, so that it is not looked at again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PhotoFaces {
    #[serde(rename = "n")]
    pub name: String,
    #[serde(rename = "s")]
    size: u64,
    #[serde(rename = "t")]
    time: i64,
    #[serde(rename = "m")]
    pub model: String,
    #[serde(rename = "f", default, skip_serializing_if = "Vec::is_empty")]
    pub faces: Vec<StoredFace>,
}

impl PhotoFaces {
    /// Whether the record was made by `model` from the file with this size and time.
    pub fn is_current(&self, stat: FileStat, model: &str) -> bool {
        self.size == stat.length && self.time == stat.last_write_utc.ticks() && self.model == model
    }
}

/// A move or rename of a photo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhotoMove {
    pub from_folder: String,
    pub from_name: String,
    pub to_folder: String,
    pub to_name: String,
}

/// A list of moves that could not be applied to its end.
#[derive(Debug)]
pub struct MovesStopped {
    /// Steps at the front of the list that are applied: only the rest may be applied again.
    pub done: usize,
    pub error: StoreError,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FaceState {
    pub enabled: bool,
    /// The version of the consent text the user agreed to; 0 for none.
    pub consent_version: u32,
    /// What a job passes to every write it makes.
    pub epoch: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Index {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    consent_version: u32,
    #[serde(default)]
    epoch: u64,
    #[serde(flatten)]
    people: People,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Shard {
    folder: String,
    epoch: u64,
    photos: Vec<PhotoFaces>,
}

impl Shard {
    fn position(&self, name: &str) -> Option<usize> {
        self.photos
            .iter()
            .position(|photo| photo.name == name)
            .or_else(|| self.photos.iter().position(|photo| eq_ignore_case(&photo.name, name)))
    }

    fn take(&mut self, name: &str) -> Option<PhotoFaces> {
        self.position(name).map(|at| self.photos.remove(at))
    }
}

/// A face to show a person with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaceSample {
    pub folder: String,
    pub name: String,
    /// x, y, width, height in the picture it was found in.
    pub rect: [i32; 4],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonOverview {
    pub id: u32,
    /// Empty for a person nobody has named.
    pub name: String,
    /// Photos with a face of the person, as [`FaceStore::photos_of`] lists them.
    pub photos: usize,
    /// The largest stored face of the person.
    pub sample: Option<FaceSample>,
}

/// The right to write: the lock, held until dropped, and the index read under it.
struct Writer {
    _lock: File,
    index: Index,
}

pub struct FaceStore {
    file_system: Arc<dyn FileSystem>,
    dir: PathBuf,
    lock_wait: Duration,
    max_bytes: u64,
}

impl fmt::Debug for FaceStore {
    /// `dyn FileSystem` has no `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FaceStore").finish_non_exhaustive()
    }
}

impl FaceStore {
    /// `dir`: `AppPaths::faces_dir`.
    pub fn new(file_system: Arc<dyn FileSystem>, dir: PathBuf) -> Self {
        Self {
            file_system,
            dir,
            lock_wait: DEFAULT_LOCK_WAIT,
            max_bytes: MAX_BYTES,
        }
    }

    /// The largest file read or written, 64 MiB unless replaced.
    #[must_use]
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    #[must_use]
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.lock_wait = wait;
        self
    }

    fn store(&self, path: PathBuf) -> JsonStore {
        JsonStore::new(Arc::clone(&self.file_system), path, VERSION)
            .with_max_bytes(self.max_bytes)
            .with_lock_wait(self.lock_wait)
    }

    fn index_store(&self) -> JsonStore {
        self.store(self.dir.join(INDEX_NAME))
    }

    fn shard_path(&self, folder: &str) -> PathBuf {
        self.dir.join(shard_file_name(folder))
    }

    fn lock(&self) -> Result<File, StoreError> {
        lock_file(self.file_system.as_ref(), &self.dir.join(LOCK_NAME), self.lock_wait)?.ok_or(StoreError::Busy)
    }

    /// Without `faces.json` nothing is read or created.
    fn index(&self) -> Result<Index, StoreError> {
        let store = self.index_store();
        if !store.exists() {
            return Ok(Index::default());
        }
        Ok(store.read_typed::<Index>()?.unwrap_or_default())
    }

    fn write_index(&self, index: &Index) -> Result<(), StoreError> {
        self.index_store().replace_typed(index)
    }

    /// `None` when writing is not allowed: no consent, or "delete all" ran since `epoch`.
    fn writer(&self, epoch: u64) -> Result<Option<Writer>, StoreError> {
        if !self.index_store().exists() {
            return Ok(None);
        }
        let lock = self.lock()?;
        let index = self.index()?;
        Ok((index.enabled && index.epoch == epoch).then_some(Writer { _lock: lock, index }))
    }

    pub fn state(&self) -> Result<FaceState, StoreError> {
        let index = self.index()?;
        Ok(FaceState {
            enabled: index.enabled,
            consent_version: index.consent_version,
            epoch: index.epoch,
        })
    }

    pub fn people(&self) -> Result<Vec<Person>, StoreError> {
        Ok(self.index()?.people.all().to_vec())
    }

    /// The user consented to the text of `consent_version`. The epoch of the store, or `None` for version 0.
    pub fn enable(&self, consent_version: u32) -> Result<Option<u64>, StoreError> {
        if consent_version == 0 {
            return Ok(None);
        }
        let _lock = self.lock()?;
        let mut index = self.index()?;
        // A faces.json that was lost must not bring back an epoch an earlier job holds.
        if !self.index_store().exists() {
            index.epoch = fresh_epoch();
        }
        index.enabled = true;
        index.consent_version = consent_version;
        self.write_index(&index)?;
        Ok(Some(index.epoch))
    }

    /// Stops all writing; what is stored stays.
    pub fn disable(&self) -> Result<(), StoreError> {
        if !self.index_store().exists() {
            return Ok(());
        }
        let _lock = self.lock()?;
        let mut index = self.index()?;
        index.enabled = false;
        self.write_index(&index)
    }

    /// Turns the feature off and wipes persons and faces. Returns the files that could not be deleted; lock files may
    /// stay, they hold nothing. The faces are deleted even when `faces.json` cannot be written first.
    pub fn delete_all(&self) -> Result<Vec<PathBuf>, StoreError> {
        if !self.file_system.directory_exists(&self.dir) {
            return Ok(Vec::new());
        }
        let _lock = self.lock()?;
        let index = match self.index() {
            Ok(old) => {
                // Kept only so that no id is given twice.
                let mut people = old.people;
                people.clear();
                Index {
                    epoch: old.epoch.saturating_add(1),
                    people,
                    ..Index::default()
                }
            }
            // A file that cannot be read is replaced too.
            Err(_) => Index {
                epoch: fresh_epoch(),
                ..Index::default()
            },
        };
        let written = self.write_index(&index);
        if written.is_err() {
            // Without the file the store is off. This frees room on a full disk and removes a newer file, which is
            // never replaced. The faces go whether or not it works.
            let _ = self.file_system.delete(&self.dir.join(INDEX_NAME));
        }
        let mut left = Vec::new();
        for file in self.file_system.enumerate_files(&self.dir, "*")? {
            let keep = file
                .file_name()
                .is_some_and(|name| path_eq_ignore_case(Path::new(name), Path::new(INDEX_NAME)))
                || file
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("lock"));
            if !keep && self.file_system.delete(&file).is_err() {
                left.push(file);
            }
        }
        if written.is_err() {
            self.write_index(&index)?;
        }
        Ok(left)
    }

    /// The shard in the file `path`; `None` when there is none, or it is of another epoch.
    fn shard_at(&self, path: &Path, epoch: u64) -> Result<Option<Shard>, StoreError> {
        let store = self.store(path.to_path_buf());
        if !store.exists() {
            return Ok(None);
        }
        Ok(store.read_typed::<Shard>()?.filter(|shard| shard.epoch == epoch))
    }

    /// The shard of `folder`, or an empty one. A file that holds another folder is damaged.
    fn shard_of(&self, folder: &str, epoch: u64) -> Result<Shard, StoreError> {
        match self.shard_at(&self.shard_path(folder), epoch)? {
            Some(shard) if shard_file_name(&shard.folder) == shard_file_name(folder) => Ok(shard),
            Some(_) => Err(StoreError::Damaged),
            None => Ok(Shard {
                folder: folder.to_owned(),
                epoch,
                photos: Vec::new(),
            }),
        }
    }

    /// Writes the shard; one without photos is deleted.
    fn write_shard(&self, shard: &Shard) -> Result<(), StoreError> {
        let path = self.shard_path(&shard.folder);
        if shard.photos.is_empty() {
            self.file_system.delete(&path)?;
            return Ok(());
        }
        self.store(path).replace_typed(shard)
    }

    /// The stored faces of the photos of `folder`.
    pub fn folder(&self, folder: &str) -> Result<Vec<PhotoFaces>, StoreError> {
        let epoch = self.index()?.epoch;
        Ok(self.shard_of(folder, epoch)?.photos)
    }

    /// Stores what was found in photos of one folder, in one write. A photo stored before keeps who its faces are.
    /// `false` when writing is not allowed.
    pub fn record_scans(&self, epoch: u64, folder: &str, scans: Vec<ScannedPhoto>) -> Result<bool, StoreError> {
        let Some(mut writer) = self.writer(epoch)? else {
            return Ok(false);
        };
        let mut shard = self.shard_of(folder, epoch)?;
        for scan in scans {
            let old = shard.take(&scan.name);
            let mut carried = carried_tags(old.as_ref(), &scan);
            for (face, (tag, before)) in scan.faces.iter().zip(&mut carried) {
                if let (Some(id), Some(before), Some(old)) = (tag.person, before.as_ref(), old.as_ref()) {
                    let now = (&face.embedding, scan.model.as_str());
                    writer.index.people.follow(id, (before, &old.model), now, tag.by_hand);
                }
                writer.index.people.place(&face.embedding, &scan.model, tag);
            }
            let faces = scan
                .faces
                .into_iter()
                .zip(carried)
                .map(|(face, (tag, _))| StoredFace {
                    rect: face.rect,
                    points: face.points,
                    embedding: face.embedding,
                    tag,
                })
                .collect();
            shard.photos.push(PhotoFaces {
                name: scan.name,
                size: scan.stat.length,
                time: scan.stat.last_write_utc.ticks(),
                model: scan.model,
                faces,
            });
        }
        // The persons first: a face must not name an id that could be given again.
        self.write_index(&writer.index)?;
        self.write_shard(&shard)?;
        Ok(true)
    }

    fn change_face(
        &self,
        epoch: u64,
        folder: &str,
        name: &str,
        rect: [i32; 4],
        change: impl FnOnce(&mut People, &str, &mut StoredFace) -> bool,
    ) -> Result<bool, StoreError> {
        let Some(mut writer) = self.writer(epoch)? else {
            return Ok(false);
        };
        let mut shard = self.shard_of(folder, epoch)?;
        let Some(at) = shard.position(name) else {
            return Ok(false);
        };
        let Some(photo) = shard.photos.get_mut(at) else {
            return Ok(false);
        };
        let Some(face) = photo.faces.iter_mut().find(|face| face.rect == rect) else {
            return Ok(false);
        };
        if !change(&mut writer.index.people, &photo.model, face) {
            return Ok(false);
        }
        self.write_index(&writer.index)?;
        self.write_shard(&shard)?;
        Ok(true)
    }

    /// The user says who the face in the box `rect` is; `None`: somebody new.
    pub fn assign(
        &self,
        epoch: u64,
        folder: &str,
        name: &str,
        rect: [i32; 4],
        person: Option<u32>,
    ) -> Result<bool, StoreError> {
        self.change_face(epoch, folder, name, rect, |people, model, face| {
            people.assign(&face.embedding, model, &mut face.tag, person)
        })
    }

    /// The user says the face in the box `rect` is not the person it has.
    pub fn reject(&self, epoch: u64, folder: &str, name: &str, rect: [i32; 4]) -> Result<bool, StoreError> {
        self.change_face(epoch, folder, name, rect, |people, model, face| {
            people.reject(&face.embedding, model, &mut face.tag)
        })
    }

    fn change_people(&self, epoch: u64, change: impl FnOnce(&mut People) -> bool) -> Result<bool, StoreError> {
        let Some(mut writer) = self.writer(epoch)? else {
            return Ok(false);
        };
        if !change(&mut writer.index.people) {
            return Ok(false);
        }
        self.write_index(&writer.index)?;
        Ok(true)
    }

    pub fn rename_person(&self, epoch: u64, id: u32, name: &str) -> Result<bool, StoreError> {
        self.change_people(epoch, |people| people.rename(id, name))
    }

    pub fn merge_people(&self, epoch: u64, into: u32, from: u32) -> Result<bool, StoreError> {
        self.change_people(epoch, |people| people.merge(into, from))
    }

    pub fn delete_person(&self, epoch: u64, id: u32) -> Result<bool, StoreError> {
        self.change_people(epoch, |people| people.delete(id))
    }

    /// Lets the records follow moved and renamed photos, in the order given. A photo without a record is skipped.
    /// Returns how many records moved. A list is applied once: names can be used again in it (renumbering), so after a
    /// failure only the steps from [`MovesStopped::done`] on may be given again.
    pub fn apply_moves(&self, epoch: u64, moves: &[PhotoMove]) -> Result<usize, MovesStopped> {
        let not_begun = |error| MovesStopped { done: 0, error };
        let Some(_writer) = self.writer(epoch).map_err(not_begun)? else {
            return Ok(0);
        };
        let mut moved = 0;
        for (done, step) in moves.iter().enumerate() {
            if self
                .apply_move(epoch, step)
                .map_err(|error| MovesStopped { done, error })?
            {
                moved += 1;
            }
        }
        Ok(moved)
    }

    /// One step, under the writer's lock. A step that failed can be applied again.
    fn apply_move(&self, epoch: u64, step: &PhotoMove) -> Result<bool, StoreError> {
        let mut from = self.shard_of(&step.from_folder, epoch)?;
        let Some(mut record) = from.take(&step.from_name) else {
            return Ok(false);
        };
        record.name.clone_from(&step.to_name);
        if shard_file_name(&step.from_folder) == shard_file_name(&step.to_folder) {
            from.take(&step.to_name);
            from.photos.push(record);
            self.write_shard(&from)?;
        } else {
            let mut to = self.shard_of(&step.to_folder, epoch)?;
            to.take(&step.to_name);
            to.photos.push(record);
            // The new place first: an interruption leaves two records, not none.
            self.write_shard(&to)?;
            self.write_shard(&from)?;
        }
        Ok(true)
    }

    /// Drops the records of photos that are gone. `listed`: the file names of the folder, or `None` when it could not
    /// be listed completely (an unplugged drive), which drops nothing. Returns how many were dropped.
    pub fn prune(&self, epoch: u64, folder: &str, listed: Option<&[String]>) -> Result<usize, StoreError> {
        let Some(listed) = listed else {
            return Ok(0);
        };
        let Some(_writer) = self.writer(epoch)? else {
            return Ok(0);
        };
        let mut shard = self.shard_of(folder, epoch)?;
        let before = shard.photos.len();
        shard
            .photos
            .retain(|photo| listed.iter().any(|name| eq_ignore_case(name, &photo.name)));
        let dropped = before - shard.photos.len();
        if dropped > 0 {
            self.write_shard(&shard)?;
        }
        Ok(dropped)
    }

    /// Every shard of `epoch`. A shard that is damaged or of a newer version is left out.
    fn each_shard(&self, epoch: u64, mut visit: impl FnMut(Shard)) -> Result<(), StoreError> {
        if !self.file_system.directory_exists(&self.dir) {
            return Ok(());
        }
        for file in self.file_system.enumerate_files(&self.dir, "*.json")? {
            if file
                .file_name()
                .is_some_and(|name| path_eq_ignore_case(Path::new(name), Path::new(INDEX_NAME)))
            {
                continue;
            }
            match self.shard_at(&file, epoch) {
                Ok(Some(shard)) => visit(shard),
                Ok(None) | Err(StoreError::Damaged | StoreError::Newer) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// (folder, file name) of every photo with a face of the person. A shard that is damaged or of a newer version is
    /// left out.
    pub fn photos_of(&self, person: u32) -> Result<Vec<(String, String)>, StoreError> {
        let index = self.index()?;
        let Some(person) = index.people.get(person) else {
            return Ok(Vec::new());
        };
        let mut found = Vec::new();
        self.each_shard(index.epoch, |shard| {
            for photo in shard.photos {
                let shows = photo.faces.iter().any(|face| {
                    face.tag
                        .person
                        .is_some_and(|id| id == person.id || person.also.contains(&id))
                });
                if shows {
                    found.push((shard.folder.clone(), photo.name));
                }
            }
        })?;
        found.sort();
        Ok(found)
    }

    /// The state and every person with its photo count and a face, from one read of the store.
    pub fn overview(&self) -> Result<(FaceState, Vec<PersonOverview>), StoreError> {
        let index = self.index()?;
        let state = FaceState {
            enabled: index.enabled,
            consent_version: index.consent_version,
            epoch: index.epoch,
        };
        let mut found: Vec<PersonOverview> = Vec::new();
        let mut places = HashMap::new();
        for (at, person) in index.people.all().iter().enumerate() {
            for id in person.also.iter().chain([&person.id]) {
                places.insert(*id, at);
            }
            found.push(PersonOverview {
                id: person.id,
                name: person.name.clone(),
                photos: 0,
                sample: None,
            });
        }
        if found.is_empty() {
            return Ok((state, found));
        }
        let mut largest = vec![0i64; found.len()];
        self.each_shard(index.epoch, |shard| {
            for photo in &shard.photos {
                let mut shown = HashSet::new();
                for face in &photo.faces {
                    let Some(&at) = face.tag.person.and_then(|id| places.get(&id)) else {
                        continue;
                    };
                    let (Some(person), Some(best)) = (found.get_mut(at), largest.get_mut(at)) else {
                        continue;
                    };
                    if shown.insert(at) {
                        person.photos += 1;
                    }
                    let [_, _, width, height] = face.rect;
                    let area = i64::from(width.max(0)) * i64::from(height.max(0));
                    let here = (shard.folder.as_str(), photo.name.as_str());
                    // The same face for every order of the files.
                    let better = area > *best
                        || (area == *best
                            && person
                                .sample
                                .as_ref()
                                .is_some_and(|held| here < (held.folder.as_str(), held.name.as_str())));
                    if better {
                        *best = area;
                        person.sample = Some(FaceSample {
                            folder: shard.folder.clone(),
                            name: photo.name.clone(),
                            rect: face.rect,
                        });
                    }
                }
            }
        })?;
        Ok((state, found))
    }
}

/// An epoch no earlier job can hold: the time in microseconds.
fn fresh_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(u64::MAX, |since| u64::try_from(since.as_micros()).unwrap_or(u64::MAX))
}

fn boxed(rect: [i32; 4]) -> [f32; 4] {
    rect.map(|value| value as f32)
}

/// Who the faces of `scan` are, as far as the record stored before tells: faces are paired by place and likeness, each
/// at most once, the best pairs first. With each tag, the embedding the face it came from had.
fn carried_tags(old: Option<&PhotoFaces>, scan: &ScannedPhoto) -> Vec<(Tag, Option<Embedding>)> {
    let mut tags = vec![(Tag::default(), None); scan.faces.len()];
    let Some(old) = old else {
        return tags;
    };
    let same_model = old.model == scan.model;
    let mut pairs = Vec::new();
    for (before, held) in old.faces.iter().enumerate() {
        for (after, face) in scan.faces.iter().enumerate() {
            let place = overlap(boxed(held.rect), boxed(face.rect));
            // Embeddings of two models say nothing about each other: the place alone decides then.
            let likeness = if same_model {
                held.embedding.cosine(&face.embedding)
            } else {
                0.0
            };
            let same = if same_model {
                (place >= SAME_PLACE && likeness >= SAME_PERSON) || likeness >= SAME_FACE
            } else {
                place >= SAME_PLACE
            };
            if same {
                pairs.push((place + likeness, before, after));
            }
        }
    }
    pairs.sort_by(|a, b| b.0.total_cmp(&a.0).then((a.1, a.2).cmp(&(b.1, b.2))));
    let mut used = vec![false; old.faces.len()];
    let mut filled = vec![false; scan.faces.len()];
    for (_, before, after) in pairs {
        let (Some(used), Some(filled), Some(held), Some(carried)) = (
            used.get_mut(before),
            filled.get_mut(after),
            old.faces.get(before),
            tags.get_mut(after),
        ) else {
            continue;
        };
        if !*used && !*filled {
            (*used, *filled) = (true, true);
            *carried = (held.tag.clone(), Some(held.embedding));
        }
    }
    tags
}
