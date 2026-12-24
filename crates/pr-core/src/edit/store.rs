//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E1; ADR-D-2026-12-22): which recipe belongs to which
//! photo, kept in `edits.json` (see [`json_store`](crate::library::json_store) for the sharing and damage rules).
//!
//! A photo is known by its path and by a fingerprint of its image data, so a recipe is found again after a rename or
//! on a copy, and a rating written into a JPEG does not lose it. An entry is never moved to another path: a photo found
//! elsewhere gets its own copy ([`EditStore::adopt`]).
//!
//! `gone` marks an entry whose picture was not at its path when last seen; a live entry wins over it. At its own
//! path again, a `gone` entry counts unless a live entry of the same picture has lost its file (it was moved back).
//!
//! ```json
//! {"version": 1, "edits": [{"path": "D:\\p\\1.jpg", "hash": "<64 hex>", "length": 123,
//!   "exposure": 50, "temperature": 0, "tint": 0, "contrast": 0,
//!   "crop": {"ratio_width": 3, "ratio_height": 2, "size": 900, "offset_x": 0, "offset_y": -200}, "gone": true}]}
//! ```
//!
//! The crop is a [`CropRecipe`]. The first form of it (plan PR E1, written by no release) was a `left`, `top`, `width`,
//! `height` rectangle in 100 000 units per side. One as wide as it is high keeps the image's ratio and is read as that;
//! another cannot be converted without the image's size: it crops nothing and stays in the file.
//!
//! The later values are one object `develop` in the entry (ADR-D-2026-12-24). An older build rewrites the same file, and
//! its reset or adopt can drop an entry with that object, so a copy of every non-empty one is kept beside the entries:
//!
//! ```json
//! "develop_backup": [{"path": "D:\\p\\1.jpg", "hash": "<64 hex>", "length": 123, "develop": {"highlights": -40},
//!   "stamp": {"exposure": 50, "temperature": 0, "tint": 0, "contrast": 0}}]
//! ```
//!
//! `gone` is stored as the entry has it; `stamp` records the older values at the time of writing. Reading the file puts
//! a lost object back from its copy; the next change of the entries writes it and rebuilds the copies.

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};

use super::develop_json;
use super::recipe::{CROP_SIZE_FULL, CropRecipe, DevelopTone, EditRecipe, Geometry};
use crate::abstractions::FileSystem;
use crate::library::json_store::{JsonStore, StoreError};
use crate::session::store::Sha256;
use crate::text::ignore_case_key;

/// How much of the image data the fingerprint hashes. BMP and TIFF are hashed whole: uncompressed, pictures of one
/// size have one length and can start alike.
pub const HASHED_BYTES: u64 = 64 * 1024;
/// A JPEG with more segments than this before its image data is not walked further.
const MAX_SEGMENTS: usize = 4096;
/// Nor is one with more fill bytes than this, over all segments: each is a read of one byte.
const MAX_FILL_BYTES: u32 = 64 * 1024;

const VERSION: u64 = 1;
const EDITS: &str = "edits";
const PATH: &str = "path";
const HASH: &str = "hash";
const LENGTH: &str = "length";
const EXPOSURE: &str = "exposure";
const TEMPERATURE: &str = "temperature";
const TINT: &str = "tint";
const CONTRAST: &str = "contrast";
const CROP: &str = "crop";
const RATIO_WIDTH: &str = "ratio_width";
const RATIO_HEIGHT: &str = "ratio_height";
const SIZE: &str = "size";
const OFFSET_X: &str = "offset_x";
const OFFSET_Y: &str = "offset_y";
const CROP_KEYS: [&str; 5] = [RATIO_WIDTH, RATIO_HEIGHT, SIZE, OFFSET_X, OFFSET_Y];
/// Units per side of the E1 rectangle.
const E1_UNITS: u64 = 100_000;
const LEFT: &str = "left";
const TOP: &str = "top";
const WIDTH: &str = "width";
const HEIGHT: &str = "height";
const GONE: &str = "gone";
const DEVELOP: &str = "develop";
const BACKUP: &str = "develop_backup";
const STAMP: &str = "stamp";

/// What identifies the picture in a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint {
    /// SHA-256 of the first [`HASHED_BYTES`] of the image data (all of it for BMP and TIFF).
    pub hash: [u8; 32],
    /// Bytes from the start of the image data to the end of the file; tells apart burst frames that start alike.
    pub length: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhotoIdentity {
    pub fingerprint: Fingerprint,
    /// The image data was found by walking the JPEG segments, so metadata before it does not count.
    pub jpeg: bool,
}

struct ImageSpan {
    start: u64,
    length: u64,
    jpeg: bool,
    /// The whole image data is hashed (BMP, TIFF).
    whole: bool,
}

/// `None` at the end of the file.
fn read_byte<R: Read + ?Sized>(reader: &mut R) -> io::Result<Option<u8>> {
    let mut byte = [0];
    match reader.read_exact(&mut byte) {
        Ok(()) => Ok(Some(byte[0])),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(error) => Err(error),
    }
}

/// The offset of the first DQT or SOF marker of a JPEG (the file starts with SOI and the reader is behind it).
/// `None` for anything else than a well-formed run of segments.
fn jpeg_image_start<R: Read + Seek + ?Sized>(reader: &mut R) -> io::Result<Option<u64>> {
    let mut position: u64 = 2;
    let mut fill: u32 = 0;
    for _ in 0..MAX_SEGMENTS {
        if read_byte(reader)? != Some(0xFF) {
            return Ok(None);
        }
        position = position.saturating_add(1);
        let marker = loop {
            let Some(byte) = read_byte(reader)? else {
                return Ok(None);
            };
            position = position.saturating_add(1);
            if byte != 0xFF {
                break byte;
            }
            fill = fill.saturating_add(1);
            if fill > MAX_FILL_BYTES {
                return Ok(None);
            }
        };
        match marker {
            0xDB | 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                return Ok(Some(position.saturating_sub(2)));
            }
            // Markers without a length.
            0x01 | 0xD0..=0xD7 => {}
            0x00 | 0xD9 | 0xDA => return Ok(None),
            _ => {
                let (Some(high), Some(low)) = (read_byte(reader)?, read_byte(reader)?) else {
                    return Ok(None);
                };
                let Some(body) = u16::from_be_bytes([high, low]).checked_sub(2) else {
                    return Ok(None);
                };
                reader.seek(SeekFrom::Current(i64::from(body)))?;
                position = position.saturating_add(2).saturating_add(u64::from(body));
            }
        }
    }
    Ok(None)
}

/// Where the image data is. The content decides, not the extension; only a bounded run of headers is read.
fn image_span<R: Read + Seek + ?Sized>(reader: &mut R) -> io::Result<ImageSpan> {
    let end = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;
    let magic = [read_byte(reader)?, read_byte(reader)?];
    let mut start = None;
    if magic == [Some(0xFF), Some(0xD8)] {
        start = jpeg_image_start(reader)?;
    }
    Ok(ImageSpan {
        start: start.unwrap_or(0),
        length: end.saturating_sub(start.unwrap_or(0)),
        jpeg: start.is_some(),
        whole: matches!(
            magic,
            [Some(b'B'), Some(b'M')] | [Some(b'I'), Some(b'I')] | [Some(b'M'), Some(b'M')]
        ),
    })
}

fn identity_of<R: Read + Seek + ?Sized>(reader: &mut R, span: &ImageSpan) -> io::Result<PhotoIdentity> {
    reader.seek(SeekFrom::Start(span.start))?;
    let mut rest = (&mut *reader).take(if span.whole { u64::MAX } else { HASHED_BYTES });
    let mut chunk = vec![0; 64 * 1024];
    let mut hasher = Sha256::new();
    loop {
        match rest.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => hasher.update(chunk.get(..count).unwrap_or_default()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(PhotoIdentity {
        fingerprint: Fingerprint {
            hash: hasher.finalize(),
            length: span.length,
        },
        jpeg: span.jpeg,
    })
}

/// The identity of the photo `reader` holds. Takes any seekable source, so bytes already in RAM serve as well as a
/// file.
pub fn identify<R: Read + Seek + ?Sized>(reader: &mut R) -> io::Result<PhotoIdentity> {
    let span = image_span(reader)?;
    identity_of(reader, &span)
}

/// One entry of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditEntry {
    pub path: String,
    pub fingerprint: Fingerprint,
    pub recipe: EditRecipe,
    pub gone: bool,
    /// `false`: its `develop` object is damaged or from a newer version. `recipe` then lacks those values, and the entry
    /// is neither used nor changed.
    pub readable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Match {
    None,
    /// Same path, same picture.
    Exact(EditRecipe),
    /// Same path, not a JPEG, other content: the recipe is kept and the change is to be reported.
    Changed(EditRecipe),
    /// The picture of an entry of another path; the caller persists it with [`EditStore::adopt`].
    Cloned {
        recipe: EditRecipe,
        from: String,
    },
    /// Entries of other paths with this picture disagree: treated as no edit.
    Ambiguous,
    /// An entry that would answer is not [`EditEntry::readable`]: the edit of this photo is unknown.
    Unreadable,
}

/// What [`EditBook::match_photo`] found. A recipe in it may be neutral, which means no edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lookup {
    /// `None` when the file did not have to be hashed.
    pub identity: Option<PhotoIdentity>,
    pub found: Match,
}

/// The entries of the file in memory; answers without any disk access of its own (the caller's `exists` probe aside).
#[derive(Debug, Clone, Default)]
pub struct EditBook {
    entries: Vec<EditEntry>,
    by_path: HashMap<String, Vec<usize>>,
    lengths: HashSet<u64>,
}

impl EditBook {
    fn new(entries: Vec<EditEntry>) -> Self {
        let mut by_path: HashMap<String, Vec<usize>> = HashMap::new();
        let mut lengths = HashSet::new();
        for (index, entry) in entries.iter().enumerate() {
            by_path.entry(ignore_case_key(&entry.path)).or_default().push(index);
            lengths.insert(entry.fingerprint.length);
        }
        Self {
            entries,
            by_path,
            lengths,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The entries of one path, oldest first.
    fn at_path(&self, path: &str) -> impl DoubleEndedIterator<Item = &EditEntry> {
        self.by_path
            .get(&ignore_case_key(path))
            .into_iter()
            .flatten()
            .filter_map(|&index| self.entries.get(index))
    }

    /// The entry of the picture last seen at `path`.
    pub fn entry(&self, path: &str) -> Option<&EditEntry> {
        self.at_path(path)
            .rfind(|entry| !entry.gone)
            .or_else(|| self.at_path(path).next_back())
    }

    /// `exists` tells whether a file is at a path. It is asked only for a picture that is back at a path it had left
    /// and that has live entries elsewhere, or for a path without the picture's entry when the entries of other paths
    /// disagree (those whose file is missing are the path it just left); it can block on an unreachable share.
    pub fn find(&self, path: &str, identity: &PhotoIdentity, exists: &dyn Fn(&str) -> bool) -> Match {
        let fingerprint = identity.fingerprint;
        let same = |entry: &&EditEntry| entry.fingerprint == fingerprint;
        if let Some(entry) = self
            .at_path(path)
            .rfind(|entry| !entry.gone && entry.fingerprint == fingerprint)
        {
            return if entry.readable {
                Match::Exact(entry.recipe)
            } else {
                Match::Unreadable
            };
        }
        if let Some(own) = self.at_path(path).rfind(same) {
            // A live entry whose file is missing may be this picture before it was moved back, and then it is newer.
            // One whose file is there is another copy (a volume that was offline keeps its own recipe).
            let moved = self
                .entries
                .iter()
                .filter(same)
                .filter(|entry| !entry.gone && !exists(&entry.path));
            return agreed(moved).unwrap_or(if own.readable {
                Match::Exact(own.recipe)
            } else {
                Match::Unreadable
            });
        }
        let live = self.entries.iter().filter(same).any(|entry| !entry.gone);
        let pool: Vec<&EditEntry> = self
            .entries
            .iter()
            .filter(same)
            .filter(|entry| !(live && entry.gone))
            .collect();
        match agreed(pool.iter().copied()) {
            Some(Match::Ambiguous) => {
                // An entry whose file is missing is the path this photo just left; a copy still there keeps its own
                // recipe.
                let missing = pool.iter().copied().filter(|entry| !exists(&entry.path));
                return match agreed(missing) {
                    Some(found @ Match::Cloned { .. }) => found,
                    _ => Match::Ambiguous,
                };
            }
            Some(found) => return found,
            None => {}
        }
        // Other image data in a JPEG is another picture; elsewhere it may be the same one, rewritten.
        match self.at_path(path).rfind(|entry| !entry.gone) {
            Some(entry) if !identity.jpeg && !entry.readable => Match::Unreadable,
            Some(entry) if !identity.jpeg => Match::Changed(entry.recipe),
            _ => Match::None,
        }
    }

    /// [`Self::find`] that reads no more than it needs: nothing with no entries, only the headers when no entry has
    /// this path or an image of this length.
    pub fn match_photo<R: Read + Seek + ?Sized>(
        &self,
        path: &str,
        reader: &mut R,
        exists: &dyn Fn(&str) -> bool,
    ) -> io::Result<Lookup> {
        let unknown = Lookup {
            identity: None,
            found: Match::None,
        };
        if self.is_empty() {
            return Ok(unknown);
        }
        let span = image_span(reader)?;
        if !self.lengths.contains(&span.length) && !self.by_path.contains_key(&ignore_case_key(path)) {
            return Ok(unknown);
        }
        let identity = identity_of(reader, &span)?;
        Ok(Lookup {
            identity: Some(identity),
            found: self.find(path, &identity, exists),
        })
    }
}

/// A clone of the last of `pool` when all of it has one recipe; `None` when it is empty.
fn agreed<'a>(pool: impl Iterator<Item = &'a EditEntry>) -> Option<Match> {
    let pool: Vec<&EditEntry> = pool.collect();
    let (first, last) = (pool.first()?, pool.last()?);
    Some(if pool.iter().any(|entry| !entry.readable) {
        Match::Unreadable
    } else if pool.iter().any(|entry| entry.recipe != first.recipe) {
        Match::Ambiguous
    } else {
        Match::Cloned {
            recipe: first.recipe,
            from: last.path.clone(),
        }
    })
}

fn hex(hash: &[u8; 32]) -> String {
    hash.iter().fold(String::with_capacity(64), |mut text, byte| {
        // Writing into a String cannot fail.
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn unhex(text: &str) -> Option<[u8; 32]> {
    let digits = text.as_bytes();
    if digits.len() != 64 || !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut hash = [0u8; 32];
    for (byte, pair) in hash.iter_mut().zip(digits.chunks_exact(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(hash)
}

/// The integer of `key`: 0 when absent, `None` when it is something else. One too large for `i64` saturates.
fn integer(fields: &Map<String, Value>, key: &str) -> Option<i64> {
    match fields.get(key) {
        None => Some(0),
        Some(Value::Number(number)) => number.as_i64().or_else(|| number.as_u64().map(|_| i64::MAX)),
        Some(_) => None,
    }
}

pub(super) fn slider(fields: &Map<String, Value>, key: &str) -> Option<i32> {
    let value = integer(fields, key)?;
    Some(i32::try_from(value).unwrap_or(if value < 0 { i32::MIN } else { i32::MAX }))
}

fn crop_side(fields: &Map<String, Value>, key: &str) -> Option<u64> {
    u64::try_from(integer(fields, key)?.max(0)).ok()
}

/// The E1 rectangle as a crop. Only one as wide as it is high (the image's own ratio) converts.
fn from_e1(left: u64, top: u64, width: u64, height: u64) -> Option<CropRecipe> {
    let side = width.min(E1_UNITS);
    if side == 0 || side != height.min(E1_UNITS) {
        return None;
    }
    let free = E1_UNITS.saturating_sub(side);
    // 0..=free becomes -1000..=1000, to the nearest step; a full side has no position.
    let offset = |at: u64| {
        let steps = at
            .min(free)
            .saturating_mul(2000)
            .saturating_add(free / 2)
            .checked_div(free);
        steps.map_or(0, |steps| i32::try_from(steps).unwrap_or(2000).saturating_sub(1000))
    };
    let size = i32::try_from(side.saturating_add(50) / 100).unwrap_or(CROP_SIZE_FULL);
    Some(CropRecipe {
        size: size.clamp(1, CROP_SIZE_FULL),
        offset_x: offset(left),
        offset_y: offset(top),
        ..CropRecipe::default()
    })
}

/// The `crop` object of an entry: `None` when it is damaged, `Some(None)` when it crops nothing this build can show.
fn parse_crop(value: &Value) -> Option<Option<CropRecipe>> {
    let fields = value.as_object()?;
    if CROP_KEYS.iter().any(|key| fields.contains_key(*key)) {
        let size = if fields.contains_key(SIZE) {
            slider(fields, SIZE)?
        } else {
            CROP_SIZE_FULL
        };
        return Some(Some(CropRecipe {
            ratio_width: slider(fields, RATIO_WIDTH)?,
            ratio_height: slider(fields, RATIO_HEIGHT)?,
            size,
            offset_x: slider(fields, OFFSET_X)?,
            offset_y: slider(fields, OFFSET_Y)?,
        }));
    }
    Some(from_e1(
        crop_side(fields, LEFT)?,
        crop_side(fields, TOP)?,
        crop_side(fields, WIDTH)?,
        crop_side(fields, HEIGHT)?,
    ))
}

/// An E1 rectangle that could not be converted: it must survive a save that sets no crop.
fn is_unconverted(crop: &Value) -> bool {
    let side = |key: &str| {
        crop.as_object()
            .and_then(|fields| crop_side(fields, key))
            .is_some_and(|side| side > 0)
    };
    matches!(parse_crop(crop), Some(None)) && side(WIDTH) && side(HEIGHT)
}

fn parse_entry(item: &Value) -> Option<EditEntry> {
    let fields = item.as_object()?;
    let crop = match fields.get(CROP) {
        None => None,
        Some(crop) => parse_crop(crop)?,
    };
    let (develop, geometry, readable) = match fields.get(DEVELOP).map(develop_json::read) {
        None => (DevelopTone::default(), Geometry::default(), true),
        Some(Ok((develop, geometry))) => (develop, geometry, true),
        Some(Err(_)) => (DevelopTone::default(), Geometry::default(), false),
    };
    let recipe = EditRecipe {
        exposure: slider(fields, EXPOSURE)?,
        temperature: slider(fields, TEMPERATURE)?,
        tint: slider(fields, TINT)?,
        contrast: slider(fields, CONTRAST)?,
        crop,
        develop,
        geometry,
    };
    Some(EditEntry {
        path: fields.get(PATH)?.as_str()?.to_owned(),
        fingerprint: Fingerprint {
            hash: unhex(fields.get(HASH)?.as_str()?)?,
            length: fields.get(LENGTH)?.as_u64()?,
        },
        recipe: recipe.clamped(),
        gone: match fields.get(GONE) {
            None => false,
            Some(gone) => gone.as_bool()?,
        },
        readable,
    })
}

/// `Damaged` for any shape this build does not write. The result is in the order of the file.
fn parse(fields: &Map<String, Value>) -> Result<Vec<EditEntry>, StoreError> {
    let Some(list) = fields.get(EDITS) else {
        return Ok(Vec::new());
    };
    list.as_array()
        .and_then(|list| list.iter().map(parse_entry).collect())
        .ok_or(StoreError::Damaged)
}

/// One record of `develop_backup`.
struct Backup<'a> {
    path: &'a str,
    fingerprint: Fingerprint,
    gone: bool,
    develop: &'a Value,
}

/// `None` for a record that gives nothing back.
fn parse_backup(item: &Value) -> Option<Backup<'_>> {
    let fields = item.as_object()?;
    Some(Backup {
        path: fields.get(PATH)?.as_str()?,
        fingerprint: Fingerprint {
            hash: unhex(fields.get(HASH)?.as_str()?)?,
            length: fields.get(LENGTH)?.as_u64()?,
        },
        gone: match fields.get(GONE) {
            None => false,
            Some(gone) => gone.as_bool()?,
        },
        develop: fields
            .get(DEVELOP)
            .filter(|develop| develop.as_object().is_some_and(|object| !object.is_empty()))?,
    })
}

/// The entries of the file, raw and parsed, in the same order, with what an older build dropped given back:
///
/// - an entry of the path, picture and `gone` state of a record that has no `develop` object gets that of the record;
/// - a record whose path and picture have no entry at all makes one with neutral older values, before the others.
///
/// A record never crosses between a live and a `gone` entry, and of several for one place the last counts.
///
/// A limit: an older adopt over an entry it had marked `gone` leaves a live entry that looks like its reset followed by
/// an edit, so the record of the live entry from before goes to that copy.
fn healed(fields: &Map<String, Value>) -> Result<(Vec<Value>, Vec<EditEntry>), StoreError> {
    let entries = parse(fields)?;
    let mut list = fields.get(EDITS).and_then(Value::as_array).cloned().unwrap_or_default();
    let Some(records) = fields.get(BACKUP).and_then(Value::as_array) else {
        return Ok((list, entries));
    };
    let mut places: HashMap<(String, Fingerprint), Vec<(usize, bool)>> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let place = (ignore_case_key(&entry.path), entry.fingerprint);
        places.entry(place).or_default().push((index, entry.gone));
    }
    let mut added = HashSet::new();
    let mut front = Vec::new();
    let mut given = false;
    for record in records.iter().rev().filter_map(parse_backup) {
        let place = (ignore_case_key(record.path), record.fingerprint);
        if let Some(at) = places.get(&place) {
            let last = at.iter().rfind(|(_, gone)| *gone == record.gone);
            let item = last.and_then(|&(index, _)| list.get_mut(index));
            if let Some(fields) = item.and_then(Value::as_object_mut)
                && !fields.contains_key(DEVELOP)
            {
                fields.insert(DEVELOP.into(), record.develop.clone());
                given = true;
            }
        } else if added.insert((place, record.gone)) {
            let mut fields = Map::new();
            fill(&mut fields, record.path, record.fingerprint, &EditRecipe::default());
            fields.insert(DEVELOP.into(), record.develop.clone());
            let mut item = Value::Object(fields);
            if record.gone {
                set_gone(&mut item);
            }
            front.push(item);
        }
    }
    if front.is_empty() && !given {
        return Ok((list, entries));
    }
    front.reverse();
    front.append(&mut list);
    let entries = front.iter().map(parse_entry).collect::<Option<_>>();
    Ok((front, entries.ok_or(StoreError::Damaged)?))
}

/// The backup record of an entry; `None` without a non-empty `develop` object.
fn backup_of(item: &Value) -> Option<Value> {
    let fields = item.as_object()?;
    fields.get(DEVELOP)?.as_object().filter(|develop| !develop.is_empty())?;
    let copy = |keys: &[&str]| -> Map<String, Value> {
        keys.iter()
            .filter_map(|&key| Some((key.to_owned(), fields.get(key)?.clone())))
            .collect()
    };
    let mut record = copy(&[PATH, HASH, LENGTH, GONE, DEVELOP]);
    let stamp = copy(&[EXPOSURE, TEMPERATURE, TINT, CONTRAST, CROP]);
    record.insert(STAMP.into(), Value::Object(stamp));
    Some(Value::Object(record))
}

/// The entry holds `develop` keys this build does not know.
fn has_unknown(item: &Value) -> bool {
    item.get(DEVELOP)
        .and_then(Value::as_object)
        .is_some_and(develop_json::has_unknown_keys)
}

fn set_gone(item: &mut Value) {
    if let Some(fields) = item.as_object_mut() {
        fields.insert(GONE.into(), true.into());
    }
}

/// Writes what this build knows into an entry and keeps what it does not.
fn fill(fields: &mut Map<String, Value>, path: &str, fingerprint: Fingerprint, recipe: &EditRecipe) {
    fields.insert(PATH.into(), path.into());
    fields.insert(HASH.into(), hex(&fingerprint.hash).into());
    fields.insert(LENGTH.into(), fingerprint.length.into());
    fields.insert(EXPOSURE.into(), recipe.exposure.into());
    fields.insert(TEMPERATURE.into(), recipe.temperature.into());
    fields.insert(TINT.into(), recipe.tint.into());
    fields.insert(CONTRAST.into(), recipe.contrast.into());
    fields.remove(GONE);
    // An entry that has the object keeps it, `{}` for neutral values, so that an older backup cannot come back. One that
    // never used the new values gets no key.
    if let Some(Value::Object(develop)) = fields.get_mut(DEVELOP) {
        develop_json::write(develop, recipe.develop, recipe.geometry);
    } else if !recipe.develop.is_neutral() || !recipe.geometry.is_neutral() {
        let mut develop = Map::new();
        develop_json::write(&mut develop, recipe.develop, recipe.geometry);
        fields.insert(DEVELOP.into(), Value::Object(develop));
    }
    let old = fields.remove(CROP);
    let Some(crop) = recipe.crop else {
        if let Some(old) = old.filter(is_unconverted) {
            fields.insert(CROP.into(), old);
        }
        return;
    };
    let mut object = match old {
        Some(Value::Object(object)) => object,
        _ => Map::new(),
    };
    for key in [LEFT, TOP, WIDTH, HEIGHT] {
        object.remove(key);
    }
    object.insert(RATIO_WIDTH.into(), crop.ratio_width.into());
    object.insert(RATIO_HEIGHT.into(), crop.ratio_height.into());
    object.insert(SIZE.into(), crop.size.into());
    object.insert(OFFSET_X.into(), crop.offset_x.into());
    object.insert(OFFSET_Y.into(), crop.offset_y.into());
    fields.insert(CROP.into(), Value::Object(object));
}

pub struct EditStore {
    store: JsonStore,
    file_system: Arc<dyn FileSystem>,
}

impl fmt::Debug for EditStore {
    /// `dyn FileSystem` has no `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditStore")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl EditStore {
    pub fn new(file_system: Arc<dyn FileSystem>, path: PathBuf) -> Self {
        Self {
            store: JsonStore::new(Arc::clone(&file_system), path, VERSION),
            file_system,
        }
    }

    #[must_use]
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.store = self.store.with_lock_wait(wait);
        self
    }

    /// With no file this takes no lock and creates nothing.
    pub fn load(&self) -> Result<EditBook, StoreError> {
        if !self.store.exists() {
            return Ok(EditBook::default());
        }
        let (_, entries) = healed(&self.store.read()?)?;
        Ok(EditBook::new(entries))
    }

    /// The user's recipe for the picture at `path`; a neutral one is a reset. An entry of another picture that was at
    /// this path is kept, marked `gone`. So is an entry of this picture whose file is missing while the one at `path`
    /// is there: it is this photo before a rename, and must give way if the photo is renamed back. Unchanged values
    /// write nothing. An entry with unknown `develop` keys is never removed. Over an entry that is not
    /// [`EditEntry::readable`] this is [`StoreError::Newer`] and writes nothing. Call it off the UI thread: looking for
    /// the files can block on an unreachable share.
    pub fn save(&self, path: &str, fingerprint: Fingerprint, recipe: &EditRecipe) -> Result<(), StoreError> {
        let recipe = recipe.clamped();
        if recipe.is_neutral() && !self.store.exists() {
            return Ok(());
        }
        let key = ignore_case_key(path);
        // Before the lock of the change, as in `adopt`. Nothing is concluded about other entries when the photo itself
        // is not there.
        let left: HashSet<String> = if self.file_system.file_exists(Path::new(path)) {
            self.load()?
                .entries
                .iter()
                .filter(|entry| !entry.gone && entry.fingerprint == fingerprint)
                .filter(|entry| ignore_case_key(&entry.path) != key)
                .filter(|entry| !self.file_system.file_exists(Path::new(&entry.path)))
                .map(|entry| ignore_case_key(&entry.path))
                .collect()
        } else {
            HashSet::new()
        };
        self.change(|entries, list| {
            let own = |entry: &EditEntry| entry.fingerprint == fingerprint && ignore_case_key(&entry.path) == key;
            // The entry a lookup of this path answers with is the one to write.
            let target = entries
                .iter()
                .rposition(|entry| !entry.gone && own(entry))
                .or_else(|| entries.iter().rposition(own));
            if target
                .and_then(|index| entries.get(index))
                .is_some_and(|entry| !entry.readable)
            {
                return Err(StoreError::Newer);
            }
            // What a reset must not remove: unknown keys, and an older entry this build cannot read.
            let holds = list
                .iter()
                .zip(&entries)
                .any(|(item, entry)| own(entry) && (!entry.readable || has_unknown(item)));
            // A reset of a picture that is also edited elsewhere stays as an entry: without it the next lookup would
            // take the other recipe again.
            let keep = !recipe.is_neutral()
                || holds
                || entries.iter().any(|entry| {
                    entry.fingerprint == fingerprint && !own(entry) && (!entry.readable || !entry.recipe.is_neutral())
                });
            for (item, entry) in list.iter_mut().zip(&entries) {
                let entry_key = ignore_case_key(&entry.path);
                let replaced = entry.fingerprint != fingerprint && entry_key == key;
                let renamed_from = entry.fingerprint == fingerprint && left.contains(&entry_key);
                if !entry.gone && (replaced || renamed_from) {
                    set_gone(item);
                }
            }
            if !keep {
                let mut removed = entries.iter().map(own);
                list.retain(|_| !removed.next().unwrap_or(false));
                return Ok(());
            }
            let found = match target {
                Some(index) => list.get_mut(index).and_then(Value::as_object_mut),
                None => None,
            };
            if let Some(fields) = found {
                fill(fields, path, fingerprint, &recipe);
            } else {
                let mut fields = Map::new();
                fill(&mut fields, path, fingerprint, &recipe);
                list.push(Value::Object(fields));
            }
            Ok(())
        })
    }

    /// Persists a [`Match::Cloned`]: the picture at `path` gets its own copy of the entry of `from`. That entry stays;
    /// it is marked `gone` when its file is missing or its volume is offline, as is every other entry of this picture
    /// with the same recipe. A `gone` entry at `path` is replaced only by one whose file is missing; one with unknown
    /// `develop` keys, or not readable, stays beside the copy. The copy always has a `develop` object. Call it off the UI
    /// thread: looking for the files can block on an unreachable share.
    pub fn adopt(&self, path: &str, fingerprint: Fingerprint, from: &str) -> Result<(), StoreError> {
        if !self.store.exists() {
            return Ok(());
        }
        let key = ignore_case_key(path);
        let source_key = ignore_case_key(from);
        // Before the lock of the change: other windows must not wait for an unreachable share.
        let missing: HashSet<String> = self
            .load()?
            .entries
            .iter()
            .filter(|entry| entry.fingerprint == fingerprint)
            .filter(|entry| !entry.gone || ignore_case_key(&entry.path) == source_key)
            .filter(|entry| !self.file_system.file_exists(Path::new(&entry.path)))
            .map(|entry| ignore_case_key(&entry.path))
            .collect();
        self.change(|entries, list| {
            let at =
                |entry: &EditEntry, key: &str| entry.fingerprint == fingerprint && ignore_case_key(&entry.path) == key;
            // Another window was first.
            if entries.iter().any(|entry| !entry.gone && at(entry, &key)) {
                return Ok(());
            }
            let Some(source) = entries.iter().rposition(|entry| at(entry, &source_key)) else {
                return Ok(());
            };
            let Some((Value::Object(mut copy), source_entry)) = list.get(source).cloned().zip(entries.get(source))
            else {
                return Ok(());
            };
            let own = entries.iter().rposition(|entry| at(entry, &key));
            if own.is_some() && (source_entry.gone || !missing.contains(&source_key)) {
                return Ok(());
            }
            let beside = own
                .and_then(|index| list.get(index).zip(entries.get(index)))
                .is_some_and(|(item, entry)| !entry.readable || has_unknown(item));
            copy.insert(PATH.into(), path.into());
            copy.remove(GONE);
            // Also when the source has none: a backup of what was here before must not be given to the copy.
            copy.entry(DEVELOP).or_insert_with(|| Value::Object(Map::new()));
            for (item, entry) in list.iter_mut().zip(&entries) {
                if entry.gone {
                    continue;
                }
                let entry_key = ignore_case_key(&entry.path);
                let left = entry.fingerprint == fingerprint
                    && missing.contains(&entry_key)
                    && (entry_key == source_key
                        || (entry.readable && source_entry.readable && entry.recipe == source_entry.recipe));
                if left || entry_key == key {
                    set_gone(item);
                }
            }
            match own.filter(|_| !beside).and_then(|index| list.get_mut(index)) {
                Some(item) => *item = Value::Object(copy),
                None => list.push(Value::Object(copy)),
            }
            Ok(())
        })
    }

    /// Reloads the file and lets `change` edit the raw entries (`entries` describes them, in the same order). Nothing
    /// is written when the entries stay the same as they were read, what was given back from the backups included;
    /// otherwise the backups are rebuilt from the entries.
    fn change(
        &self,
        change: impl FnOnce(Vec<EditEntry>, &mut Vec<Value>) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        self.store.update(|fields| {
            let (mut list, entries) = healed(fields)?;
            let before = list.clone();
            change(entries, &mut list)?;
            if list == before {
                return Ok(false);
            }
            let backups: Vec<Value> = list.iter().filter_map(backup_of).collect();
            if backups.is_empty() {
                fields.remove(BACKUP);
            } else {
                fields.insert(BACKUP.into(), backups.into());
            }
            fields.insert(EDITS.into(), list.into());
            Ok(true)
        })
    }
}
